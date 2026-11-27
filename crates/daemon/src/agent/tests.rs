//! The agent loop driven by a scripted model and fake tools: every flow is deterministic.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use harness_llm::{
    BlockKind, Completion, ErrorKind, Event, EventStream, LlmError, Provider, Request,
};
use harness_proto::conversation::{Block, Message, ProviderId, Role, StopReason, ToolDef, Usage};
use harness_proto::message::SendMode;
use harness_proto::session::{
    AbortReason, EventRecord, InputMode, SessionEvent, SessionId, SessionState, SubscriptionItem,
    TurnOutcome,
};
use harness_store::Store;
use serde_json::{Value, json};
use tokio::sync::{Barrier, Notify};

use super::models::{ChoiceFuture, ModelChoice, ModelSource};
use super::tools::{Tool, ToolContext, ToolFuture, ToolOutput, Tools};
use super::{Agents, LoopOptions, runner};

// ---- the scripted model ----

enum Step {
    /// The request fails before any output.
    Fail(LlmError),
    Stream(Vec<Item>),
}

enum Item {
    Event(Box<Event>),
    /// Waits until the test releases it.
    Gate(Arc<Notify>),
    /// Fails mid-stream.
    Error(LlmError),
}

#[derive(Default)]
struct Scripted {
    steps: Mutex<VecDeque<Step>>,
    requests: Mutex<Vec<Request>>,
}

impl Scripted {
    fn push(&self, step: Step) {
        self.steps.lock().unwrap().push_back(step);
    }

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }
}

impl Provider for Scripted {
    fn id(&self) -> ProviderId {
        ProviderId::Anthropic
    }

    fn stream<'a>(
        &'a self,
        request: &'a Request,
    ) -> Pin<Box<dyn Future<Output = Result<EventStream, LlmError>> + Send + 'a>> {
        self.requests.lock().unwrap().push(request.clone());
        let step = self.steps.lock().unwrap().pop_front();
        Box::pin(async move {
            let items = match step {
                None => {
                    return Err(LlmError::new(
                        ErrorKind::InvalidRequest,
                        "the script has no more responses",
                    ));
                }
                Some(Step::Fail(e)) => return Err(e),
                Some(Step::Stream(items)) => items,
            };
            let (tx, rx) = tokio::sync::mpsc::channel(64);
            tokio::spawn(async move {
                for item in items {
                    let sent = match item {
                        Item::Event(event) => tx.send(Ok(*event)).await,
                        Item::Gate(gate) => {
                            tokio::select! {
                                () = gate.notified() => continue,
                                () = tx.closed() => return,
                            }
                        }
                        Item::Error(e) => tx.send(Err(e)).await,
                    };
                    if sent.is_err() {
                        return;
                    }
                }
            });
            Ok(rx)
        })
    }
}

struct Models {
    provider: Arc<Scripted>,
    fail: Option<String>,
}

impl ModelSource for Models {
    fn choose<'a>(&'a self, _working_dir: &'a str) -> ChoiceFuture<'a> {
        Box::pin(async move {
            if let Some(message) = &self.fail {
                return Err(message.clone());
            }
            Ok(ModelChoice {
                model: "test-model".into(),
                reasoning: None,
                max_tokens: 1000,
                provider: Arc::clone(&self.provider) as Arc<dyn Provider>,
            })
        })
    }
}

// ---- building responses ----

fn ev(event: Event) -> Item {
    Item::Event(Box::new(event))
}

fn text_items(index: usize, text: &str) -> Vec<Item> {
    vec![
        ev(Event::BlockStart {
            index,
            kind: BlockKind::Text,
        }),
        ev(Event::TextDelta {
            index,
            text: text.into(),
        }),
        ev(Event::BlockStop {
            index,
            block: Block::text(text),
        }),
    ]
}

fn tool_items(index: usize, id: &str, name: &str, input: Value) -> Vec<Item> {
    vec![
        ev(Event::BlockStart {
            index,
            kind: BlockKind::ToolUse {
                id: id.into(),
                name: name.into(),
            },
        }),
        ev(Event::ToolInputDelta {
            index,
            partial_json: input.to_string(),
        }),
        ev(Event::BlockStop {
            index,
            block: Block::ToolUse {
                id: id.into(),
                name: name.into(),
                input,
                complete: true,
                raw: None,
            },
        }),
    ]
}

fn done(stop: StopReason) -> Item {
    ev(Event::Done(Completion {
        message: Message {
            role: Role::Assistant,
            content: Vec::new(),
        },
        stop,
        usage: Usage::default(),
    }))
}

fn answer(text: &str) -> Step {
    let mut items = text_items(0, text);
    items.push(done(StopReason::EndTurn));
    Step::Stream(items)
}

fn calls(calls: &[(&str, &str)]) -> Step {
    let mut items = Vec::new();
    for (index, (id, name)) in calls.iter().enumerate() {
        items.extend(tool_items(index, id, name, json!({"id": id})));
    }
    items.push(done(StopReason::ToolUse));
    Step::Stream(items)
}

fn temporary(message: &str) -> LlmError {
    let mut e = LlmError::new(ErrorKind::Overloaded, message);
    e.retry_after = Some(Duration::from_millis(5));
    e
}

// ---- fake tools ----

/// Answers with its input's `id`.
struct Echo;

impl Tool for Echo {
    fn def(&self) -> ToolDef {
        def("Echo")
    }
    fn run(&self, input: Value, _ctx: ToolContext) -> ToolFuture<'_> {
        Box::pin(async move { ToolOutput::text(format!("echo {}", input["id"].as_str().unwrap())) })
    }
}

/// Answers with where it ran.
struct Where;

impl Tool for Where {
    fn def(&self) -> ToolDef {
        def("Where")
    }
    fn run(&self, _input: Value, ctx: ToolContext) -> ToolFuture<'_> {
        Box::pin(async move {
            ToolOutput::text(format!("{} in {}", ctx.session, ctx.working_dir.display()))
        })
    }
}

/// Finishes only once every call to it is running at the same time.
struct Together(Arc<Barrier>);

impl Tool for Together {
    fn def(&self) -> ToolDef {
        def("Together")
    }
    fn run(&self, _input: Value, _ctx: ToolContext) -> ToolFuture<'_> {
        let barrier = Arc::clone(&self.0);
        Box::pin(async move {
            match tokio::time::timeout(Duration::from_secs(5), barrier.wait()).await {
                Ok(_) => ToolOutput::text("together"),
                Err(_) => ToolOutput::error("ran alone"),
            }
        })
    }
}

/// Waits until released (or forever), noting when it started.
struct Wait {
    started: Arc<Notify>,
    release: Arc<Notify>,
}

impl Tool for Wait {
    fn def(&self) -> ToolDef {
        def("Wait")
    }
    fn run(&self, _input: Value, _ctx: ToolContext) -> ToolFuture<'_> {
        Box::pin(async move {
            self.started.notify_one();
            self.release.notified().await;
            ToolOutput::text("waited")
        })
    }
}

fn def(name: &str) -> ToolDef {
    ToolDef {
        name: name.into(),
        description: format!("{name} tool"),
        input_schema: json!({"type": "object"}),
        deferred: false,
    }
}

// ---- the harness ----

struct Fixture {
    _dir: tempfile::TempDir,
    store: Store,
    agents: Arc<Agents>,
    model: Arc<Scripted>,
    session: SessionId,
    started: Arc<Notify>,
    release: Arc<Notify>,
}

async fn fixture() -> Fixture {
    fixture_with(None).await
}

async fn fixture_with(fail: Option<&str>) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("harness.db")).unwrap();
    let model = Arc::new(Scripted::default());
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let tools = Tools::with(vec![
        Arc::new(Echo),
        Arc::new(Where),
        Arc::new(Together(Arc::new(Barrier::new(2)))),
        Arc::new(Wait {
            started: Arc::clone(&started),
            release: Arc::clone(&release),
        }),
    ]);
    let agents = Agents::new(
        store.clone(),
        Arc::new(Models {
            provider: Arc::clone(&model),
            fail: fail.map(Into::into),
        }),
        tools,
        LoopOptions {
            max_retries: 3,
            retry_base: Duration::from_millis(5),
            max_continuations: 3,
        },
    );
    let session = store
        .create_session(None, Some(dir.path().display().to_string()))
        .await
        .unwrap()
        .session
        .id;
    Fixture {
        _dir: dir,
        store,
        agents,
        model,
        session,
        started,
        release,
    }
}

impl Fixture {
    async fn send(&self, text: &str, mode: SendMode) {
        self.agents
            .send(self.session, text.into(), mode)
            .await
            .unwrap();
    }

    async fn events(&self) -> Vec<SessionEvent> {
        runner::all_events(&self.store, self.session)
            .await
            .unwrap()
            .into_iter()
            .map(|r: EventRecord| r.event)
            .collect()
    }

    /// Waits until `n` turns have ended and the runner is idle again.
    async fn turns_ended(&self, n: usize) -> Vec<SessionEvent> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let events = self.events().await;
            let ended = events
                .iter()
                .filter(|e| matches!(e, SessionEvent::TurnEnded { .. }))
                .count();
            assert!(ended <= n, "more turns ended than expected: {events:#?}");
            let state = self.state().await;
            if ended == n && state != SessionState::Running {
                return events;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "turns didn't end: {events:#?}"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Waits until an event matching `pred` is stored.
    async fn until(&self, pred: impl Fn(&SessionEvent) -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !self.events().await.iter().any(&pred) {
            assert!(tokio::time::Instant::now() < deadline, "event never came");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn state(&self) -> SessionState {
        self.store
            .session(self.session)
            .await
            .unwrap()
            .unwrap()
            .state
    }
}

fn kinds(events: &[SessionEvent]) -> Vec<&'static str> {
    events.iter().filter_map(SessionEvent::kind).collect()
}

fn outcomes(events: &[SessionEvent]) -> Vec<TurnOutcome> {
    events
        .iter()
        .filter_map(|e| match e {
            SessionEvent::TurnEnded { outcome } => Some(outcome.clone()),
            _ => None,
        })
        .collect()
}

fn last_user_texts(request: &Request) -> Vec<String> {
    let last = request.messages.last().unwrap();
    assert_eq!(last.role, Role::User);
    last.content
        .iter()
        .map(|b| match b {
            Block::Text { text, .. } => text.clone(),
            Block::ToolResult {
                tool_use_id,
                content,
                ..
            } => format!(
                "result {tool_use_id}: {}",
                match &content[0] {
                    Block::Text { text, .. } => text.as_str(),
                    _ => "?",
                }
            ),
            other => format!("{other:?}"),
        })
        .collect()
}

// ---- tests ----

#[tokio::test]
async fn a_message_runs_one_turn() {
    let f = fixture().await;
    f.model.push(answer("Hello!"));
    f.send("hi", SendMode::Queue).await;
    let events = f.turns_ended(1).await;
    assert_eq!(
        kinds(&events),
        [
            "session.created",
            "input.added",
            "input.delivered",
            "turn.started",
            "response.started",
            "block.completed",
            "response.completed",
            "turn.ended"
        ]
    );
    assert_eq!(outcomes(&events), [TurnOutcome::Done]);
    let requests = f.model.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].model, "test-model");
    assert_eq!(requests[0].messages, vec![Message::user_text("hi")]);
    assert_eq!(requests[0].tools.len(), 4);
    assert_eq!(f.state().await, SessionState::Idle);
    assert!(f.store.inbox(f.session).await.unwrap().is_empty());
}

#[tokio::test]
async fn tool_calls_run_in_parallel_and_their_results_go_back_together() {
    let f = fixture().await;
    f.model.push(calls(&[
        ("a", "Together"),
        ("b", "Together"),
        ("c", "Echo"),
    ]));
    f.model.push(answer("All done."));
    f.send("go", SendMode::Queue).await;
    f.turns_ended(1).await;

    let requests = f.model.requests();
    assert_eq!(requests.len(), 2);
    let mut results = last_user_texts(&requests[1]);
    results.sort();
    assert_eq!(
        results,
        [
            "result a: together",
            "result b: together",
            "result c: echo c"
        ]
    );
}

#[tokio::test]
async fn tools_run_in_the_session_folder() {
    let f = fixture().await;
    f.model.push(calls(&[("a", "Where")]));
    f.model.push(answer("ok"));
    f.send("where", SendMode::Queue).await;
    f.turns_ended(1).await;
    let folder = f
        .store
        .session(f.session)
        .await
        .unwrap()
        .unwrap()
        .working_dir
        .unwrap();
    assert_eq!(
        last_user_texts(&f.model.requests()[1]),
        [format!("result a: {} in {folder}", f.session)]
    );
}

#[tokio::test]
async fn unknown_tools_get_an_error_result() {
    let f = fixture().await;
    f.model.push(calls(&[("a", "Nope")]));
    f.model.push(answer("ok"));
    f.send("go", SendMode::Queue).await;
    f.turns_ended(1).await;
    assert_eq!(
        last_user_texts(&f.model.requests()[1]),
        ["result a: There's no tool named `Nope`."]
    );
}

#[tokio::test]
async fn queued_messages_each_start_their_own_turn() {
    let f = fixture().await;
    let gate = Arc::new(Notify::new());
    let mut first = text_items(0, "One");
    first.insert(0, Item::Gate(Arc::clone(&gate)));
    first.push(done(StopReason::EndTurn));
    f.model.push(Step::Stream(first));
    f.model.push(answer("Two"));
    f.model.push(answer("Three"));

    f.send("first", SendMode::Queue).await;
    f.until(|e| matches!(e, SessionEvent::ResponseStarted { .. }))
        .await;
    f.send("second", SendMode::Queue).await;
    f.send("third", SendMode::Queue).await;
    gate.notify_one();

    let events = f.turns_ended(3).await;
    assert_eq!(outcomes(&events).len(), 3);
    let requests = f.model.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(last_user_texts(&requests[1]), ["second"]);
    assert_eq!(last_user_texts(&requests[2]), ["third"]);
}

#[tokio::test]
async fn steers_arrive_after_the_tool_results_in_the_same_turn() {
    let f = fixture().await;
    f.model.push(calls(&[("w", "Wait")]));
    f.model.push(answer("Adjusted."));
    f.send("start", SendMode::Queue).await;
    f.started.notified().await;
    f.send("use the other folder", SendMode::Steer).await;
    f.release.notify_one();

    let events = f.turns_ended(1).await;
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, SessionEvent::TurnStarted { .. }))
            .count(),
        1
    );
    let texts = last_user_texts(&f.model.requests()[1]);
    assert_eq!(texts[0], "result w: waited");
    assert!(
        texts[1].contains("while you were working:\nuse the other folder"),
        "{texts:?}"
    );
}

#[tokio::test]
async fn a_steer_as_the_model_finishes_continues_the_turn() {
    let f = fixture().await;
    let gate = Arc::new(Notify::new());
    let mut items = text_items(0, "Finished.");
    items.push(Item::Gate(Arc::clone(&gate)));
    items.push(done(StopReason::EndTurn));
    f.model.push(Step::Stream(items));
    f.model.push(answer("Also that."));
    f.send("do it", SendMode::Queue).await;
    f.until(|e| matches!(e, SessionEvent::BlockCompleted { .. }))
        .await;
    f.send("and one more thing", SendMode::Steer).await;
    gate.notify_one();

    let events = f.turns_ended(1).await;
    assert_eq!(outcomes(&events), [TurnOutcome::Done]);
    assert_eq!(f.model.requests().len(), 2);
}

#[tokio::test]
async fn interrupting_a_response_keeps_what_streamed_and_leaves_the_inbox() {
    let f = fixture().await;
    let gate = Arc::new(Notify::new());
    f.model.push(Step::Stream(vec![
        ev(Event::BlockStart {
            index: 0,
            kind: BlockKind::Text,
        }),
        ev(Event::TextDelta {
            index: 0,
            text: "Halfway thr".into(),
        }),
        Item::Gate(gate),
    ]));
    let live = f.agents.live(f.session);
    f.send("explain", SendMode::Queue).await;
    // Wait for the delta to reach the live state, then check what a joining client sees.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(SubscriptionItem::Snapshot { blocks, .. }) = live.snapshot()
            && blocks.first().is_some_and(|b| b.text == "Halfway thr")
        {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    f.send("later", SendMode::Queue).await;
    f.agents.interrupt(f.session);

    let events = f.turns_ended(1).await;
    assert_eq!(outcomes(&events), [TurnOutcome::Interrupted]);
    assert!(events.contains(&SessionEvent::BlockCompleted {
        index: 0,
        block: Block::text("Halfway thr")
    }));
    assert!(events.contains(&SessionEvent::ResponseAborted {
        reason: AbortReason::Interrupted
    }));
    // The queued message waits for the next send.
    let inbox = f.store.inbox(f.session).await.unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].text, "later");
    assert!(live.snapshot().is_none());

    // The next send delivers the waiting message first, and the model sees the interrupt.
    f.model.push(answer("Picking up."));
    f.model.push(answer("And this."));
    f.send("new", SendMode::Queue).await;
    f.turns_ended(3).await;
    let request = &f.model.requests()[1];
    assert_eq!(
        request.messages[1].content,
        vec![Block::text("Halfway thr")]
    );
    let texts = last_user_texts(request);
    assert!(texts[0].contains("interrupted"), "{texts:?}");
    assert_eq!(texts[1], "later");
}

#[tokio::test]
async fn interrupting_tools_stops_them_and_answers_each_call() {
    let f = fixture().await;
    f.model.push(calls(&[("w", "Wait"), ("e", "Echo")]));
    f.send("go", SendMode::Queue).await;
    f.started.notified().await;
    f.until(|e| matches!(e, SessionEvent::ToolResult { tool_use_id, .. } if tool_use_id == "e"))
        .await;
    f.agents.interrupt(f.session);

    let events = f.turns_ended(1).await;
    assert_eq!(outcomes(&events), [TurnOutcome::Interrupted]);
    let results: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            SessionEvent::ToolResult {
                tool_use_id,
                is_error,
                ..
            } => Some((tool_use_id.as_str(), *is_error)),
            _ => None,
        })
        .collect();
    assert_eq!(results, [("e", false), ("w", true)]);
}

#[tokio::test]
async fn send_now_interrupts_and_goes_next() {
    let f = fixture().await;
    f.model.push(calls(&[("w", "Wait")]));
    f.model.push(answer("Switching."));
    f.model.push(answer("Now the queued one."));
    f.send("long job", SendMode::Queue).await;
    f.started.notified().await;
    f.send("queued", SendMode::Queue).await;
    f.send("stop and do this", SendMode::Now).await;

    // The "now" message goes ahead of the one already waiting, which follows as usual.
    let events = f.turns_ended(3).await;
    assert_eq!(
        outcomes(&events),
        [
            TurnOutcome::Interrupted,
            TurnOutcome::Done,
            TurnOutcome::Done
        ]
    );
    let requests = f.model.requests();
    assert_eq!(
        last_user_texts(&requests[1]).last().unwrap(),
        "stop and do this"
    );
    assert_eq!(last_user_texts(&requests[2]), ["queued"]);
}

#[tokio::test]
async fn temporary_failures_are_retried() {
    let f = fixture().await;
    let live = f.agents.live(f.session);
    let mut rx = live.subscribe();
    f.model.push(Step::Fail(temporary("overloaded")));
    // Fails mid-stream after some output: that attempt vanishes from the conversation.
    let mut broken = text_items(0, "partial");
    broken.push(Item::Error(temporary("connection reset")));
    f.model.push(Step::Stream(broken));
    f.model.push(answer("Third time."));
    f.send("hi", SendMode::Queue).await;

    let events = f.turns_ended(1).await;
    assert_eq!(outcomes(&events), [TurnOutcome::Done]);
    assert!(events.contains(&SessionEvent::ResponseAborted {
        reason: AbortReason::Error
    }));
    let requests = f.model.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[2].messages, vec![Message::user_text("hi")]);
    let mut retries = Vec::new();
    while let Ok(item) = rx.try_recv() {
        if let SubscriptionItem::Retrying { attempt, .. } = item {
            retries.push(attempt);
        }
    }
    assert_eq!(retries, [1, 2]);
}

#[tokio::test]
async fn permanent_failures_end_the_turn_in_the_error_state() {
    let f = fixture().await;
    f.model.push(Step::Fail(LlmError::new(
        ErrorKind::Authentication,
        "invalid x-api-key",
    )));
    f.send("hi", SendMode::Queue).await;
    let events = f.turns_ended(1).await;
    assert_eq!(
        outcomes(&events),
        [TurnOutcome::Failed {
            message: "invalid x-api-key".into()
        }]
    );
    assert_eq!(f.state().await, SessionState::Error);

    // Sending again tries again, with the earlier message still in the conversation.
    f.model.push(answer("Back."));
    f.send("again", SendMode::Queue).await;
    f.turns_ended(2).await;
    assert_eq!(f.state().await, SessionState::Idle);
    assert_eq!(
        f.model.requests()[1].messages,
        vec![Message {
            role: Role::User,
            content: vec![Block::text("hi"), Block::text("again")]
        }]
    );
}

#[tokio::test]
async fn too_many_retries_fail_the_turn() {
    let f = fixture().await;
    for _ in 0..4 {
        f.model.push(Step::Fail(temporary("overloaded")));
    }
    f.send("hi", SendMode::Queue).await;
    let events = f.turns_ended(1).await;
    assert_eq!(
        outcomes(&events),
        [TurnOutcome::Failed {
            message: "overloaded".into()
        }]
    );
    assert_eq!(f.model.requests().len(), 4);
}

#[tokio::test]
async fn a_cut_off_response_continues() {
    let f = fixture().await;
    let mut cut = text_items(0, "The first half");
    cut.extend(tool_items(1, "x", "Echo", json!({"id": "x"})));
    cut.push(done(StopReason::MaxTokens));
    f.model.push(Step::Stream(cut));
    f.model.push(answer(" and the rest."));
    f.send("write", SendMode::Queue).await;
    let events = f.turns_ended(1).await;
    assert_eq!(outcomes(&events), [TurnOutcome::Done]);
    let request = &f.model.requests()[1];
    // The cut-off call never ran and isn't sent back.
    assert_eq!(
        request.messages[1].content,
        vec![Block::text("The first half")]
    );
    assert!(last_user_texts(request)[0].contains("Resume directly"));
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, SessionEvent::ToolResult { .. }))
    );
}

#[tokio::test]
async fn no_model_available_fails_the_turn() {
    let f = fixture_with(Some("there's no anthropic credential")).await;
    f.send("hi", SendMode::Queue).await;
    let events = f.turns_ended(1).await;
    assert_eq!(
        outcomes(&events),
        [TurnOutcome::Failed {
            message: "there's no anthropic credential".into()
        }]
    );
    // The message is in the conversation, so it isn't lost.
    assert!(events.iter().any(|e| matches!(
        e,
        SessionEvent::InputDelivered { text, mode: InputMode::Queue, .. } if text == "hi"
    )));
}

#[tokio::test]
async fn a_turn_left_running_by_a_stopped_daemon_is_ended_on_start() {
    let f = fixture().await;
    for event in [
        SessionEvent::TurnStarted {
            model: "m".into(),
            reasoning: None,
        },
        SessionEvent::ResponseStarted { model: "m".into() },
        SessionEvent::BlockCompleted {
            index: 0,
            block: Block::ToolUse {
                id: "t".into(),
                name: "Echo".into(),
                input: json!({}),
                complete: true,
                raw: None,
            },
        },
    ] {
        f.store.append(f.session, event).await.unwrap();
    }
    assert_eq!(f.state().await, SessionState::Running);
    f.agents.recover().await.unwrap();

    let events = f.events().await;
    assert_eq!(
        kinds(&events[events.len() - 3..]),
        ["response.aborted", "tool.result", "turn.ended"]
    );
    assert_eq!(outcomes(&events), [TurnOutcome::Interrupted]);
    assert_eq!(f.state().await, SessionState::Idle);
}
