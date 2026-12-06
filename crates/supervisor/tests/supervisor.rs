//! The supervisor run in-process against a temporary folder, driven through its client.

use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::Duration;

use hame_platform::paths::Paths;
use hame_proto::rpc::client::{self, Subscription};
use hame_proto::supervisor::{
    Forget, List, ProcessInfo, ProcessState, Signal, Spawn, StopSignal, Watch,
};
use hame_supervisor::{Options, SupervisorClient};

struct Running {
    _dir: tempfile::TempDir,
    paths: Paths,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn start() -> Running {
    let dir = tempfile::Builder::new()
        .prefix("s")
        // Short enough for a Unix socket path; Windows pipe names don't depend on it.
        .tempdir_in(if cfg!(unix) {
            std::path::PathBuf::from("/tmp")
        } else {
            std::env::temp_dir()
        })
        .unwrap();
    let root = dir.path().to_path_buf();
    let paths = Paths::in_folder(&root);
    let run_paths = paths.clone();
    let task = tokio::spawn(async move {
        hame_supervisor::run(
            run_paths,
            Options {
                idle_timeout: Duration::from_secs(600),
            },
            std::future::pending(),
        )
        .await
        .unwrap();
    });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while paths.supervisor_socket().connect().await.is_err() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "supervisor didn't start"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Running {
        _dir: dir,
        paths,
        task,
    }
}

/// Where the tests' commands write their output, as the daemon would name it.
static OUTPUTS: LazyLock<tempfile::TempDir> = LazyLock::new(|| tempfile::tempdir().unwrap());

fn spec(id: &str, argv: &[&str]) -> Spawn {
    Spawn {
        id: id.into(),
        argv: argv.iter().map(|s| s.to_string()).collect(),
        cwd: None,
        env: vec![],
        output: OUTPUTS.path().join(id).display().to_string(),
    }
}

/// Spawns and waits for the exit event.
async fn run_to_exit(client: &SupervisorClient, spec: Spawn) -> ProcessInfo {
    let mut exits = client.stream(Watch {}).await.unwrap();
    let id = spec.id.clone();
    client.call(spec).await.unwrap();
    wait_exit(&mut exits, &id).await
}

async fn wait_exit(exits: &mut Subscription<ProcessInfo>, id: &str) -> ProcessInfo {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let info = exits.next().await.unwrap().unwrap();
            if info.id == id {
                return info;
            }
        }
    })
    .await
    .expect("no exit event")
}

/// A command's output, with Windows line endings read as `\n`.
fn output(info: &ProcessInfo) -> String {
    std::fs::read_to_string(&info.output)
        .unwrap()
        .replace("\r\n", "\n")
}

/// A script for the OS's own shell: `sh -c` on Unix, `cmd /C` on Windows.
fn script<'a>(unix: &'a str, windows: &'a str) -> Vec<&'a str> {
    if cfg!(windows) {
        vec!["cmd", "/C", windows]
    } else {
        vec!["sh", "-c", unix]
    }
}

/// A command that runs for 100 seconds.
const SLEEPER: &[&str] = if cfg!(windows) {
    &["powershell", "-NoProfile", "-Command", "Start-Sleep 100"]
} else {
    &["sleep", "100"]
};

fn code(info: &ProcessInfo) -> Option<i32> {
    match info.state {
        ProcessState::Exited { code, .. } => code,
        ref other => panic!("not exited: {other:?}"),
    }
}

fn alive(pid: u32) -> bool {
    hame_platform::process::ProcessGroup { pid }.is_alive()
}

#[tokio::test]
async fn a_commands_output_and_exit_code_are_kept() {
    let s = start().await;
    let client = SupervisorClient::connect(&s.paths).await.unwrap();
    let ok = run_to_exit(&client, spec("ok", &script("echo hi", "echo hi"))).await;
    assert_eq!(code(&ok), Some(0));
    assert_eq!(output(&ok), "hi\n");
    let failed = run_to_exit(&client, spec("fail", &script("exit 3", "exit 3"))).await;
    assert_eq!(code(&failed), Some(3));
    // The exit is also recorded on disk, for daemons that weren't connected.
    let exit = s.paths.processes().join("fail").join("exit.json");
    assert!(
        std::fs::read_to_string(exit)
            .unwrap()
            .contains("\"code\": 3")
    );
}

#[tokio::test]
async fn stdout_and_stderr_share_one_file_in_order() {
    let s = start().await;
    let client = SupervisorClient::connect(&s.paths).await.unwrap();
    let info = run_to_exit(
        &client,
        spec(
            "mixed",
            &script(
                "echo a; echo b >&2; echo c; echo d >&2",
                "echo a&(echo b)1>&2&echo c&(echo d)1>&2",
            ),
        ),
    )
    .await;
    assert_eq!(output(&info), "a\nb\nc\nd\n");
}

#[tokio::test]
async fn commands_run_in_the_folder_and_environment_given() {
    let s = start().await;
    let client = SupervisorClient::connect(&s.paths).await.unwrap();
    let work = tempfile::tempdir().unwrap();
    let mut spec = spec(
        "env",
        &script("pwd; echo \"$HAME_TEST_VAR\"", "cd&echo %HAME_TEST_VAR%"),
    );
    spec.cwd = Some(work.path().display().to_string());
    spec.env = vec![("HAME_TEST_VAR".into(), "set by spec".into())];
    let info = run_to_exit(&client, spec).await;
    let out = output(&info);
    let mut lines = out.lines();
    let pwd = PathBuf::from(lines.next().unwrap());
    assert_eq!(
        pwd.canonicalize().unwrap(),
        work.path().canonicalize().unwrap()
    );
    assert_eq!(lines.next(), Some("set by spec"));
}

#[cfg(unix)]
#[tokio::test]
async fn terminate_stops_a_command() {
    let s = start().await;
    let client = SupervisorClient::connect(&s.paths).await.unwrap();
    let mut exits = client.stream(Watch {}).await.unwrap();
    client.call(spec("sleeper", SLEEPER)).await.unwrap();
    client
        .call(Signal {
            id: "sleeper".into(),
            signal: StopSignal::Terminate,
        })
        .await
        .unwrap();
    let info = wait_exit(&mut exits, "sleeper").await;
    assert!(
        matches!(
            info.state,
            ProcessState::Exited {
                signal: Some(15),
                ..
            }
        ),
        "{:?}",
        info.state
    );
}

#[tokio::test]
async fn signals_reach_the_whole_process_group() {
    let s = start().await;
    let client = SupervisorClient::connect(&s.paths).await.unwrap();
    let mut exits = client.stream(Watch {}).await.unwrap();
    // The shell starts a background child, prints its pid, and waits.
    let info = client
        .call(spec(
            "group",
            &if cfg!(windows) {
                vec![
                    "powershell",
                    "-NoProfile",
                    "-Command",
                    "$p = Start-Process powershell -ArgumentList '-NoProfile','-Command','Start-Sleep 100' -PassThru -NoNewWindow; $p.Id; $p.WaitForExit()",
                ]
            } else {
                vec!["sh", "-c", "sleep 100 & echo $!; wait"]
            },
        ))
        .await
        .unwrap();
    let child_pid: u32 = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(line) = std::fs::read_to_string(&info.output)
                .unwrap()
                .lines()
                .next()
            {
                return line.trim().parse().unwrap();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(alive(child_pid));

    client
        .call(Signal {
            id: "group".into(),
            signal: StopSignal::Kill,
        })
        .await
        .unwrap();
    wait_exit(&mut exits, "group").await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while alive(child_pid) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the background child survived"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn many_commands_at_once_each_keep_their_own_output_and_exit() {
    let s = start().await;
    let client = std::sync::Arc::new(SupervisorClient::connect(&s.paths).await.unwrap());
    let mut exits = client.stream(Watch {}).await.unwrap();
    for i in 0..30 {
        let echo = format!("echo {i}");
        client
            .call(spec(&format!("c{i}"), &script(&echo, &echo)))
            .await
            .unwrap();
    }
    let mut done = std::collections::HashMap::new();
    while done.len() < 30 {
        let info = tokio::time::timeout(Duration::from_secs(20), exits.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        done.insert(info.id.clone(), info);
    }
    for i in 0..30 {
        let info = &done[&format!("c{i}")];
        assert_eq!(code(info), Some(0));
        assert_eq!(output(info), format!("{i}\n"));
    }
    assert_eq!(client.call(List {}).await.unwrap().processes.len(), 30);
}

#[tokio::test]
async fn bad_or_reused_ids_are_refused_and_forget_removes_only_ended_commands() {
    let s = start().await;
    let client = SupervisorClient::connect(&s.paths).await.unwrap();
    assert!(matches!(
        client.call(spec("../escape", &["true"])).await,
        Err(client::Error::Remote(e)) if e.message.contains("invalid process id")
    ));
    assert!(matches!(
        client.call(spec("empty", &[])).await,
        Err(client::Error::Remote(e)) if e.message.contains("argv is empty")
    ));
    assert!(matches!(
        client.call(spec("missing", &["definitely-not-a-program-xyz"])).await,
        Err(client::Error::Remote(e)) if e.message.contains("could not start")
    ));
    assert!(
        !s.paths.processes().join("missing").exists(),
        "a failed start leaves nothing"
    );

    let mut exits = client.stream(Watch {}).await.unwrap();
    client.call(spec("long", SLEEPER)).await.unwrap();
    assert!(matches!(
        client.call(spec("long", &["true"])).await,
        Err(client::Error::Remote(e)) if e.message.contains("already in use")
    ));
    assert!(matches!(
        client.call(Forget { id: "long".into() }).await,
        Err(client::Error::Remote(e)) if e.message.contains("still running")
    ));
    client
        .call(Signal {
            id: "long".into(),
            signal: StopSignal::Kill,
        })
        .await
        .unwrap();
    wait_exit(&mut exits, "long").await;
    client.call(Forget { id: "long".into() }).await.unwrap();
    assert!(!s.paths.processes().join("long").exists());
    assert!(client.call(List {}).await.unwrap().processes.is_empty());
    assert!(matches!(
        client.call(Forget { id: "long".into() }).await,
        Err(client::Error::Remote(_))
    ));
}

/// A daemon that disconnects (or crashes) and reconnects finds its commands still running,
/// and still gets their exits and complete output.
#[tokio::test]
async fn commands_outlive_their_client() {
    let s = start().await;
    let first = SupervisorClient::connect(&s.paths).await.unwrap();
    first
        .call(spec(
            "outlive",
            &script(
                "echo before; sleep 1; echo after",
                "echo before&ping -n 2 127.0.0.1 >nul&echo after",
            ),
        ))
        .await
        .unwrap();
    drop(first);

    let second = SupervisorClient::connect(&s.paths).await.unwrap();
    let mut exits = second.stream(Watch {}).await.unwrap();
    let listed = second.call(List {}).await.unwrap().processes;
    let still_running = listed
        .iter()
        .any(|p| p.id == "outlive" && p.state == ProcessState::Running);
    let info = if still_running {
        wait_exit(&mut exits, "outlive").await
    } else {
        // It may already have finished; the record says so either way.
        listed.into_iter().find(|p| p.id == "outlive").unwrap()
    };
    assert_eq!(code(&info), Some(0));
    assert_eq!(output(&info), "before\nafter\n");
}
