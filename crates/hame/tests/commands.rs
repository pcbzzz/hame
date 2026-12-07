//! The Bash and PowerShell tools end to end: a real daemon and supervisor, with the model
//! replaced by a local server scripting its tool calls (docs/architecture/tools.md#bash).

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::{Home, ScriptedApi, TEXT_REPLY, add_provider, session, tool_call};
use hame_client::{Client, ConnectOptions, Subscription};
use hame_platform::process::ProcessGroup;
use hame_proto::control::session::{
    Answer, InputKind, InputSend, PermissionAnswer, SendMode, SessionEvent, SessionId,
    SessionInterrupt, SessionSubscribe, SubscriptionItem, TurnOutcome,
};
use hame_proto::conversation::Block;
use hame_proto::supervisor::List;
use hame_supervisor::SupervisorClient;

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
        // Git Bash comes from the global config, as a user would set it. Without it every
        // Bash test fails at whatever step first misses the tool, never saying why.
        if cfg!(windows) {
            let bash = std::env::var("HAME_TEST_GIT_BASH")
                .expect("set HAME_TEST_GIT_BASH to Git Bash's bash.exe to run these tests");
            let config = home.paths().config.join("config.toml");
            let before = std::fs::read_to_string(&config).unwrap_or_default();
            std::fs::create_dir_all(&home.paths().config).unwrap();
            std::fs::write(&config, format!("{before}[shell]\ngit_bash = '{bash}'\n")).unwrap();
        }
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
                attachments: Vec::new(),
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
            let item = tokio::time::timeout(STALL, self.sub.next())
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

/// The output file's lines, once it has at least `count`. A command's output can take as
/// long to start as a turn's next event.
async fn lines(file: &Path, count: usize) -> Vec<String> {
    let deadline = tokio::time::Instant::now() + STALL;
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

/// How long a turn may go without an event before a test gives up on it. Under a full
/// parallel run, reaching a command's first output took over 10 s once.
const STALL: Duration = Duration::from_secs(20);

/// The pid of the last background job, as the OS knows it: Git Bash numbers its own.
const LAST_JOB_PID: &str = if cfg!(windows) {
    "$(cat /proc/$!/winpid)"
} else {
    "$!"
};

/// Prints the current folder: Git Bash's `pwd` shows its own mounts (`/tmp` for the temp
/// folder), and `pwd -W` the Windows path.
const PWD: &str = if cfg!(windows) { "pwd -W" } else { "pwd" };

/// A folder as `PWD` prints it.
fn shell_dir(path: &Path) -> String {
    path.display().to_string().replace('\\', "/")
}

fn alive(pid: &str) -> bool {
    ProcessGroup {
        pid: pid.parse().unwrap(),
    }
    .is_alive()
}

/// A process's parent.
fn parent(pid: u32) -> u32 {
    let output = if cfg!(windows) {
        std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                &format!(
                    "(Get-CimInstance Win32_Process -Filter 'ProcessId={pid}').ParentProcessId"
                ),
            ])
            .output()
    } else {
        std::process::Command::new("ps")
            .args(["-o", "ppid=", "-p", &pid.to_string()])
            .output()
    };

    String::from_utf8(output.unwrap().stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

/// Kills a process outright, with no chance to clean up.
fn kill_hard(pid: u32) {
    let killed = if cfg!(windows) {
        std::process::Command::new("taskkill")
            .args(["/F", "/PID", &pid.to_string()])
            .output()
    } else {
        std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .output()
    };
    assert!(killed.unwrap().status.success());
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
                &format!(r#"{{"command":"cd src && {PWD} && echo $FROM_PROFILE && greet"}}"#),
            ),
            bash("b", &format!(r#"{{"command":"{PWD}; exit 3"}}"#)),
            bash("c", &format!(r#"{{"command":"{PWD}"}}"#)),
        ],
    )
    .await;
    let project = chat.project();
    std::fs::create_dir(project.join("src")).unwrap();

    chat.send("go").await;
    let events = chat.turn().await;

    let src = shell_dir(&project.join("src"));
    assert_eq!(result(&events, "a"), (format!("{src}\nyes\nhello"), false));
    // A failed command reports its status, and the next starts back in the working
    // directory.
    assert_eq!(result(&events, "b"), (format!("Exit code 3\n{src}"), true));
    assert_eq!(result(&events, "c"), (shell_dir(&project), false));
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
        vec![bash(
            "i",
            &format!(r#"{{"command":"sleep 30 & echo {LAST_JOB_PID}; wait"}}"#),
        )],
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
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        while !wait.exists() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the command never ran"
            );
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
        vec![bash(
            "s",
            &format!(r#"{{"command":"sleep 30 & echo {LAST_JOB_PID}; wait"}}"#),
        )],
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
            &format!(r#"{{"command":"sleep 30 & echo {LAST_JOB_PID}; wait"}}"#),
        )],
    )
    .await;
    let (output, paths) = (chat.output("c"), home.paths());
    let killer = tokio::spawn(async move {
        let child = lines(&output, 1).await.remove(0);
        // Past the supervisor's reply to the start, so the daemon is waiting on the command.
        tokio::time::sleep(Duration::from_millis(200)).await;
        // The command's parent is the supervisor.
        let listed = SupervisorClient::connect(&paths)
            .await
            .unwrap()
            .call(List {})
            .await
            .unwrap();
        let command = listed.processes.iter().find(|p| p.id == "c").unwrap();
        kill_hard(parent(command.pid));
        child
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

/// The PowerShell tool, on Windows.
#[cfg(windows)]
mod powershell {
    use super::*;

    fn powershell(id: &str, command: &str) -> String {
        let input = serde_json::json!({ "command": command }).to_string();
        tool_call(id, "PowerShell", &input)
    }

    #[tokio::test]
    async fn powershell_commands_run_and_their_folder_carries_over() {
        let home = Home::new();
        let mut chat = Chat::start(
            &home,
            vec![
                powershell(
                    "a",
                    "Set-Location src; (Get-Location).Path; $env:HAME_COMMAND",
                ),
                powershell("b", "(Get-Location).Path; exit 3"),
                powershell("c", "(Get-Location).Path; Get-Item missing"),
            ],
        )
        .await;
        let project = chat.project();
        std::fs::create_dir(project.join("src")).unwrap();

        chat.send("go").await;
        let events = chat.turn().await;

        let src = project.join("src").display().to_string();
        // The wrapper's own variables are gone before the command runs.
        assert_eq!(result(&events, "a"), (src.clone(), false));
        assert_eq!(result(&events, "b"), (format!("Exit code 3\n{src}"), true));
        // A failed cmdlet fails the call, and the next command starts back in the working
        // directory.
        let (text, is_error) = result(&events, "c");
        assert!(
            is_error && text.starts_with(&format!("Exit code 1\n{}", project.display())),
            "{text}"
        );
    }

    #[tokio::test]
    async fn a_deny_rule_blocks_a_powershell_command_under_any_alias() {
        let home = Home::new();
        std::fs::create_dir_all(&home.paths().config).unwrap();
        std::fs::write(
            home.paths().config.join("config.toml"),
            "[permissions]\ndeny = [\"PowerShell(Remove-Item *)\"]\n",
        )
        .unwrap();
        let mut chat = Chat::start(&home, vec![powershell("d", "del -r kept")]).await;
        let kept = chat.project().join("kept");
        std::fs::create_dir(&kept).unwrap();

        chat.send("go").await;
        let events = chat.turn().await;

        let (text, is_error) = result(&events, "d");
        assert!(is_error && text.starts_with("Permission denied"), "{text}");
        assert!(kept.exists());
    }

    #[tokio::test]
    async fn an_interrupt_stops_everything_a_powershell_command_started() {
        let home = Home::new();
        let mut chat = Chat::start(
            &home,
            vec![powershell(
                "i",
                "$p = Start-Process -PassThru -WindowStyle Hidden ping '-n 30 127.0.0.1'; $p.Id; $p.WaitForExit()",
            )],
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
        gone(&child).await;
    }
}
