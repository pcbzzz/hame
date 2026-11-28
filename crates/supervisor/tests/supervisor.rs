//! The supervisor run in-process against a temporary folder, driven through its client.

use std::path::{Path, PathBuf};
use std::time::Duration;

use harness_platform::paths::Paths;
use harness_proto::supervisor::{ProcessInfo, ProcessState, SpawnSpec, StopSignal};
use harness_supervisor::{ClientError, Options, SupervisorClient};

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
        .tempdir_in("/tmp")
        .unwrap();
    let root = dir.path().to_path_buf();
    let paths = Paths::resolve(|k| (k == "HARNESS_HOME").then(|| root.clone())).unwrap();
    let run_paths = paths.clone();
    let task = tokio::spawn(async move {
        harness_supervisor::run(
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
    while !paths.supervisor_socket().exists() {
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

fn spec(id: &str, argv: &[&str]) -> SpawnSpec {
    SpawnSpec {
        id: id.into(),
        argv: argv.iter().map(|s| s.to_string()).collect(),
        cwd: None,
        env: vec![],
    }
}

/// Spawns and waits for the exit event.
async fn run_to_exit(client: &SupervisorClient, spec: SpawnSpec) -> ProcessInfo {
    let mut exits = client.exits();
    let id = spec.id.clone();
    client.spawn(spec).await.unwrap();
    wait_exit(&mut exits, &id).await
}

async fn wait_exit(
    exits: &mut tokio::sync::broadcast::Receiver<ProcessInfo>,
    id: &str,
) -> ProcessInfo {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let info = exits.recv().await.unwrap();
            if info.id == id {
                return info;
            }
        }
    })
    .await
    .expect("no exit event")
}

fn output(info: &ProcessInfo) -> String {
    std::fs::read_to_string(&info.output).unwrap()
}

fn code(info: &ProcessInfo) -> Option<i32> {
    match info.state {
        ProcessState::Exited { code, .. } => code,
        ref other => panic!("not exited: {other:?}"),
    }
}

#[cfg(unix)]
fn alive(pid: i32) -> bool {
    rustix::process::Pid::from_raw(pid)
        .is_some_and(|p| rustix::process::test_kill_process(p).is_ok())
}

#[tokio::test]
async fn output_and_exit_codes() {
    let s = start().await;
    let client = SupervisorClient::connect(&s.paths).await.unwrap();
    let ok = run_to_exit(&client, spec("ok", &["echo", "hi"])).await;
    assert_eq!(code(&ok), Some(0));
    assert_eq!(output(&ok), "hi\n");
    let failed = run_to_exit(&client, spec("fail", &["sh", "-c", "exit 3"])).await;
    assert_eq!(code(&failed), Some(3));
    // The exit is also recorded on disk, for daemons that weren't connected.
    let exit = Path::new(&failed.output).with_file_name("exit.json");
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
            &["sh", "-c", "echo a; echo b >&2; echo c; echo d >&2"],
        ),
    )
    .await;
    assert_eq!(output(&info), "a\nb\nc\nd\n");
}

#[tokio::test]
async fn working_directory_and_environment() {
    let s = start().await;
    let client = SupervisorClient::connect(&s.paths).await.unwrap();
    let work = tempfile::tempdir().unwrap();
    let mut spec = spec("env", &["sh", "-c", "pwd; echo \"$HARNESS_TEST_VAR\""]);
    spec.cwd = Some(work.path().display().to_string());
    spec.env = vec![("HARNESS_TEST_VAR".into(), "set by spec".into())];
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
    let mut exits = client.exits();
    client
        .spawn(spec("sleeper", &["sleep", "100"]))
        .await
        .unwrap();
    client
        .signal("sleeper", StopSignal::Terminate)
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

#[cfg(unix)]
#[tokio::test]
async fn signals_reach_the_whole_process_group() {
    let s = start().await;
    let client = SupervisorClient::connect(&s.paths).await.unwrap();
    let mut exits = client.exits();
    // The shell starts a background child, prints its pid, and waits.
    let info = client
        .spawn(spec("group", &["sh", "-c", "sleep 100 & echo $!; wait"]))
        .await
        .unwrap();
    let child_pid: i32 = tokio::time::timeout(Duration::from_secs(10), async {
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

    client.signal("group", StopSignal::Kill).await.unwrap();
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
async fn many_commands_at_once() {
    let s = start().await;
    let client = std::sync::Arc::new(SupervisorClient::connect(&s.paths).await.unwrap());
    let mut exits = client.exits();
    for i in 0..30 {
        client
            .spawn(spec(&format!("c{i}"), &["echo", &i.to_string()]))
            .await
            .unwrap();
    }
    let mut done = std::collections::HashMap::new();
    while done.len() < 30 {
        let info = tokio::time::timeout(Duration::from_secs(20), exits.recv())
            .await
            .unwrap()
            .unwrap();
        done.insert(info.id.clone(), info);
    }
    for i in 0..30 {
        let info = &done[&format!("c{i}")];
        assert_eq!(code(info), Some(0));
        assert_eq!(output(info), format!("{i}\n"));
    }
    assert_eq!(client.list().await.unwrap().len(), 30);
}

#[tokio::test]
async fn ids_validation_and_forget() {
    let s = start().await;
    let client = SupervisorClient::connect(&s.paths).await.unwrap();
    assert!(matches!(
        client.spawn(spec("../escape", &["true"])).await,
        Err(ClientError::Failed(e)) if e.contains("invalid process id")
    ));
    assert!(matches!(
        client.spawn(spec("empty", &[])).await,
        Err(ClientError::Failed(e)) if e.contains("argv is empty")
    ));
    assert!(matches!(
        client.spawn(spec("missing", &["definitely-not-a-program-xyz"])).await,
        Err(ClientError::Failed(e)) if e.contains("could not start")
    ));
    assert!(
        !s.paths.processes().join("missing").exists(),
        "a failed start leaves nothing"
    );

    let mut exits = client.exits();
    client.spawn(spec("long", &["sleep", "100"])).await.unwrap();
    assert!(matches!(
        client.spawn(spec("long", &["true"])).await,
        Err(ClientError::Failed(e)) if e.contains("already in use")
    ));
    assert!(matches!(
        client.forget("long").await,
        Err(ClientError::Failed(e)) if e.contains("still running")
    ));
    client.signal("long", StopSignal::Kill).await.unwrap();
    wait_exit(&mut exits, "long").await;
    client.forget("long").await.unwrap();
    assert!(!s.paths.processes().join("long").exists());
    assert!(client.list().await.unwrap().is_empty());
    assert!(matches!(
        client.forget("long").await,
        Err(ClientError::Failed(_))
    ));
}

/// A daemon that disconnects (or crashes) and reconnects finds its commands still running,
/// and still gets their exits and complete output.
#[tokio::test]
async fn commands_outlive_their_client() {
    let s = start().await;
    let first = SupervisorClient::connect(&s.paths).await.unwrap();
    first
        .spawn(spec(
            "outlive",
            &["sh", "-c", "echo before; sleep 1; echo after"],
        ))
        .await
        .unwrap();
    drop(first);

    let second = SupervisorClient::connect(&s.paths).await.unwrap();
    let mut exits = second.exits();
    let listed = second.list().await.unwrap();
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
