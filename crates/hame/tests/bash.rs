//! The Bash tool end to end: a real daemon and supervisor, with the model replaced by a
//! local server scripting its tool calls (docs/architecture/tools.md#bash).

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::{Home, ScriptedApi, TEXT_REPLY, add_provider, session, tool_call};
use hame_client::{Client, ConnectOptions, Subscription};
use hame_proto::control::session::{
    Answer, InputKind, InputSend, PermissionAnswer, SendMode, SessionEvent, SessionId,
    SessionInterrupt, SessionSubscribe, SubscriptionItem, TurnOutcome,
};
use hame_proto::conversation::Block;

/// A session whose model makes the scripted calls, every one of them allowed.
struct Chat<'h> {
    home: &'h Home,
    client: Client,
    session: SessionId,
    sub: Subscription<SubscriptionItem>,
    seen: u64,
}

impl<'h> Chat<'h> {
    async fn start(home: &'h Home, responses: Vec<String>) -> Self {
        let api = ScriptedApi::start(responses);
        home.status();
        add_provider(home, &api.base_url);
        let (client, session) = session(home).await;
        let sub = subscribe(&client, session, 0).await;

        Self {
            home,
            client,
            session,
            sub,
            seen: 0,
        }
    }

    async fn send(&self, text: &str) {
        self.client
            .call(InputSend {
                session: self.session,
                text: text.into(),
                mode: SendMode::Queue,
            })
            .await
            .unwrap();
    }

    /// The events up to the end of the next turn, allowing every prompt. Follows the
    /// session to a new daemon when this one stops.
    async fn turn(&mut self) -> Vec<SessionEvent> {
        let mut events = Vec::new();
        loop {
            let item = tokio::time::timeout(Duration::from_secs(20), self.sub.next())
                .await
                .expect("the turn stalled");
            let record = match item {
                Some(Ok(SubscriptionItem::Event { record })) => record,
                Some(Ok(_)) => continue,
                Some(Err(_)) | None => {
                    self.reconnect().await;
                    continue;
                }
            };
            self.seen = record.seq;
            if let SessionEvent::PermissionRequested { id, .. } = &record.event {
                self.client
                    .call(PermissionAnswer {
                        session: self.session,
                        id: *id,
                        answer: Answer::Allow { remember: None },
                    })
                    .await
                    .unwrap();
            }
            let ended = matches!(record.event, SessionEvent::TurnEnded { .. });
            events.push(record.event);
            if ended {
                return events;
            }
        }
    }

    async fn reconnect(&mut self) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        self.client = loop {
            match Client::connect(ConnectOptions::new(self.home.paths(), "test")).await {
                Ok(client) => break client,
                Err(_) if tokio::time::Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(e) => panic!("no daemon came back: {e}"),
            }
        };
        self.sub = subscribe(&self.client, self.session, self.seen).await;
    }

    /// Where a call's command writes its output.
    fn output(&self, id: &str) -> PathBuf {
        self.home
            .paths()
            .session_tasks(&self.session.to_string())
            .join(format!("{id}.output"))
    }

    fn project(&self) -> PathBuf {
        self.home.folder("project")
    }
}

async fn subscribe(
    client: &Client,
    session: SessionId,
    after_seq: u64,
) -> Subscription<SubscriptionItem> {
    client
        .stream(SessionSubscribe { session, after_seq })
        .await
        .unwrap()
}

fn bash(id: &str, input: &str) -> String {
    tool_call(id, "Bash", input)
}

/// A call's result: its text and whether it's an error.
fn result(events: &[SessionEvent], id: &str) -> (String, bool) {
    events
        .iter()
        .find_map(|event| match event {
            SessionEvent::ToolResult {
                tool_use_id,
                content,
                is_error,
            } if tool_use_id == id => {
                let text = content
                    .iter()
                    .filter_map(|block| match block {
                        Block::Text { text, .. } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                Some((text, *is_error))
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("no result for {id} in {events:?}"))
}

/// The output file's lines, once it has at least `count`.
async fn lines(file: &Path, count: usize) -> Vec<String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let text = std::fs::read_to_string(file).unwrap_or_default();
        let lines: Vec<String> = text.lines().map(str::to_string).collect();
        if lines.len() >= count {
            return lines;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "no output in {file:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn alive(pid: &str) -> bool {
    std::process::Command::new("kill")
        .args(["-0", pid])
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap()
        .success()
}

/// Waits for a process to be gone; a stop allows 5 seconds before SIGKILL.
async fn gone(pid: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    while alive(pid) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "{pid} is still running"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn commands_get_the_users_shell_setup_and_their_folder_carries_over() {
    let home = Home::new();
    std::fs::write(
        home.user().join(".bashrc"),
        "export FROM_PROFILE=yes\nalias greet='echo hello'\n",
    )
    .unwrap();
    let mut chat = Chat::start(
        &home,
        vec![
            bash(
                "a",
                r#"{"command":"cd src && pwd && echo $FROM_PROFILE && greet"}"#,
            ),
            bash("b", r#"{"command":"pwd; exit 3"}"#),
            bash("c", r#"{"command":"pwd"}"#),
        ],
    )
    .await;
    let project = chat.project();
    std::fs::create_dir(project.join("src")).unwrap();

    chat.send("go").await;
    let events = chat.turn().await;

    let src = project.join("src").display().to_string();
    assert_eq!(result(&events, "a"), (format!("{src}\nyes\nhello"), false));
    // A failed command reports its status, and the next starts back in the working
    // directory.
    assert_eq!(result(&events, "b"), (format!("Exit code 3\n{src}"), true));
    assert_eq!(result(&events, "c"), (project.display().to_string(), false));
}

#[tokio::test]
async fn a_background_commands_end_is_told_to_the_session_and_starts_a_turn() {
    let home = Home::new();
    let mut chat = Chat::start(
        &home,
        vec![
            bash(
                "bg",
                r#"{"command":"sleep 1; echo finished","run_in_background":true}"#,
            ),
            TEXT_REPLY.into(),
        ],
    )
    .await;

    chat.send("go").await;
    let first = chat.turn().await;
    let notified = chat.turn().await;

    let (text, is_error) = result(&first, "bg");
    assert!(
        !is_error && text.contains("background with id bg"),
        "{text}"
    );
    let notice = notified
        .iter()
        .find_map(|event| match event {
            SessionEvent::InputDelivered {
                text,
                kind: InputKind::Notice,
                ..
            } => Some(text.clone()),
            _ => None,
        })
        .expect("the notice started the turn");
    assert!(notice.contains("bg exited with code 0"), "{notice}");
    assert_eq!(lines(&chat.output("bg"), 1).await, ["finished"]);
}

#[tokio::test]
async fn a_command_running_at_its_timeout_keeps_running_in_the_background() {
    let home = Home::new();
    let mut chat = Chat::start(
        &home,
        vec![
            bash("slow", r#"{"command":"sleep 2; echo late","timeout":500}"#),
            TEXT_REPLY.into(),
        ],
    )
    .await;

    chat.send("go").await;
    let first = chat.turn().await;
    let notified = chat.turn().await;

    let (text, is_error) = result(&first, "slow");
    assert!(
        !is_error && text.contains("still running at its timeout"),
        "{text}"
    );
    assert!(notified.iter().any(|event| matches!(
        event,
        SessionEvent::InputDelivered { text, kind: InputKind::Notice, .. }
            if text.contains("slow exited with code 0")
    )));
    assert_eq!(lines(&chat.output("slow"), 1).await, ["late"]);
}

#[tokio::test]
async fn an_interrupt_stops_everything_the_command_started_and_keeps_its_output() {
    let home = Home::new();
    let mut chat = Chat::start(
        &home,
        vec![bash("i", r#"{"command":"sleep 30 & echo $!; wait"}"#)],
    )
    .await;
    let (output, paths, session) = (chat.output("i"), home.paths(), chat.session);
    let interrupter = tokio::spawn(async move {
        let child = lines(&output, 1).await.remove(0);
        let client = Client::connect(ConnectOptions::new(paths, "test"))
            .await
            .unwrap();
        client.call(SessionInterrupt { session }).await.unwrap();
        child
    });

    chat.send("go").await;
    let events = chat.turn().await;
    let child = interrupter.await.unwrap();

    let (text, is_error) = result(&events, "i");
    assert!(is_error && text.contains("interrupted"), "{text}");
    assert!(text.contains(&child), "the output so far is kept: {text}");
    assert_eq!(
        events.last(),
        Some(&SessionEvent::TurnEnded {
            outcome: TurnOutcome::Interrupted
        })
    );
    // The whole process group is stopped, not just the shell.
    gone(&child).await;
}

#[tokio::test]
async fn a_restart_during_a_command_waits_on_it_without_running_it_again() {
    let home = Home::new();
    let mut chat = Chat::start(
        &home,
        vec![bash(
            "r",
            r#"{"command":"echo run >> runs.txt; sleep 2; echo done"}"#,
        )],
    )
    .await;
    let runs = chat.project().join("runs.txt");
    let (wait, mut restart) = (runs.clone(), home.cmd(&["daemon", "restart"]));
    let restarter = tokio::spawn(async move {
        while !wait.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let restarted = tokio::task::spawn_blocking(move || restart.status().unwrap());
        assert!(restarted.await.unwrap().success());
    });

    chat.send("go").await;
    let events = chat.turn().await;
    restarter.await.unwrap();

    assert_eq!(result(&events, "r"), ("done".into(), false));
    assert_eq!(std::fs::read_to_string(&runs).unwrap(), "run\n");
}

#[tokio::test]
async fn a_shutdown_during_a_command_stops_it_and_ends_the_turn_as_interrupted() {
    let home = Home::new();
    let mut chat = Chat::start(
        &home,
        vec![bash("s", r#"{"command":"sleep 30 & echo $!; wait"}"#)],
    )
    .await;
    let output = chat.output("s");
    let (mut stop, mut start) = (home.cmd(&["daemon", "stop"]), home.cmd(&["status"]));
    let stopper = tokio::spawn(async move {
        let child = lines(&output, 1).await.remove(0);
        tokio::task::spawn_blocking(move || {
            assert!(stop.output().unwrap().status.success());
            let started = start.output().unwrap();
            assert!(
                started.status.success(),
                "{}",
                String::from_utf8_lossy(&started.stderr)
            );
        })
        .await
        .unwrap();
        child
    });

    chat.send("go").await;
    let events = chat.turn().await;
    let child = stopper.await.unwrap();

    let (text, is_error) = result(&events, "s");
    assert!(is_error && text.contains("interrupted"), "{text}");
    assert_eq!(
        events.last(),
        Some(&SessionEvent::TurnEnded {
            outcome: TurnOutcome::Interrupted
        })
    );
    gone(&child).await;
}

#[tokio::test]
async fn a_supervisor_crash_during_a_command_reports_it_lost_and_stops_it() {
    let home = Home::new();
    let mut chat = Chat::start(
        &home,
        vec![bash(
            "c",
            r#"{"command":"echo $PPID; sleep 30 & echo $!; wait"}"#,
        )],
    )
    .await;
    let output = chat.output("c");
    let killer = tokio::spawn(async move {
        let pids = lines(&output, 2).await;
        // Past the supervisor's reply to the start, so the daemon is waiting on the command.
        tokio::time::sleep(Duration::from_millis(200)).await;
        // The command's parent is the supervisor.
        let killed = std::process::Command::new("kill")
            .args(["-9", &pids[0]])
            .status()
            .unwrap();
        assert!(killed.success());
        pids[1].clone()
    });

    chat.send("go").await;
    let events = chat.turn().await;
    let child = killer.await.unwrap();

    let (text, is_error) = result(&events, "c");
    assert!(is_error && text.contains("was lost"), "{text}");
    assert!(text.contains(&child), "the output so far is kept: {text}");
    // A new supervisor stops what the dead one left running.
    gone(&child).await;
}

#[tokio::test]
async fn a_broken_profile_still_lets_commands_run_and_says_why_once() {
    let home = Home::new();
    std::fs::write(home.user().join(".bashrc"), "exit 1\n").unwrap();
    let mut chat = Chat::start(
        &home,
        vec![
            bash("a", r#"{"command":"echo one"}"#),
            bash("b", r#"{"command":"echo two"}"#),
        ],
    )
    .await;

    chat.send("go").await;
    let events = chat.turn().await;

    let (first, _) = result(&events, "a");
    assert!(first.starts_with("one\n"), "{first}");
    assert!(first.contains("shell setup couldn't be loaded"), "{first}");
    assert_eq!(result(&events, "b"), ("two".into(), false));
}
