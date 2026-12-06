//! The real `hame supervisor` process: singleton, idle exit, starting on demand, and
//! recovering after the supervisor itself is killed.

mod common;

use std::process::{Child, Stdio};
use std::time::Duration;

use common::{Home, wait_until};
use hame_platform::process::ProcessGroup;
use hame_proto::supervisor::{List, ProcessState, Spawn};
use hame_supervisor::SupervisorClient;

fn spawn_supervisor(home: &Home, idle_secs: &str) -> Child {
    let child = home
        .cmd(&["supervisor"])
        .env("HAME_SUPERVISOR_IDLE_SECS", idle_secs)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    common::wait_connectable(&home.paths().supervisor_socket());
    child
}

fn alive(pid: u32) -> bool {
    ProcessGroup { pid }.is_alive()
}

#[test]
fn a_second_supervisor_refuses_to_start() {
    let home = Home::new();
    let mut first = spawn_supervisor(&home, "600");
    let out = home.cmd(&["supervisor"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("a supervisor is already running"),
        "{stderr}"
    );
    first.kill().unwrap();
    first.wait().unwrap();
}

#[tokio::test]
async fn it_exits_once_idle() {
    let home = Home::new();
    let mut supervisor = spawn_supervisor(&home, "0.5");
    // A client connecting and leaving resets the idle timer, but doesn't keep it alive.
    drop(SupervisorClient::connect(&home.paths()).await.unwrap());
    let status = tokio::task::spawn_blocking(move || supervisor.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(status.success());
    // A Windows pipe goes with its process; a Unix socket file is removed on exit.
    if cfg!(unix) {
        assert!(
            !home.paths().supervisor_socket().as_path().exists(),
            "socket removed on exit"
        );
    }
}

/// The supervisor is killed while a command runs. The command keeps running (a parent's
/// death doesn't kill its children); the next supervisor identifies it, stops it, and
/// reports it lost, with its output intact.
#[tokio::test]
async fn a_new_supervisor_cleans_up_after_a_killed_one() {
    let home = Home::new();
    let mut first = spawn_supervisor(&home, "600");
    let client = SupervisorClient::connect(&home.paths()).await.unwrap();
    let argv = if cfg!(windows) {
        vec![
            "powershell",
            "-NoProfile",
            "-Command",
            "echo started; Start-Sleep 60",
        ]
    } else {
        vec!["sh", "-c", "echo started; exec sleep 60"]
    };
    let info = client
        .call(Spawn {
            id: "orphan".into(),
            argv: argv.into_iter().map(String::from).collect(),
            cwd: None,
            env: vec![],
            output: home
                .paths()
                .state
                .join("orphan.output")
                .display()
                .to_string(),
        })
        .await
        .unwrap();
    let output = info.output.clone();
    wait_until(Duration::from_secs(5), || {
        std::fs::read_to_string(&output).is_ok_and(|o| o.contains("started"))
    });
    drop(client);

    first.kill().unwrap(); // SIGKILL: no chance to clean up
    first.wait().unwrap();
    assert!(
        alive(info.pid),
        "the command outlives its killed supervisor"
    );

    let mut second = spawn_supervisor(&home, "600");
    let client = SupervisorClient::connect(&home.paths()).await.unwrap();
    let listed = client.call(List {}).await.unwrap().processes;
    let orphan = listed.iter().find(|p| p.id == "orphan").unwrap();
    assert!(
        matches!(orphan.state, ProcessState::Lost { .. }),
        "{:?}",
        orphan.state
    );
    wait_until(Duration::from_secs(5), || !alive(info.pid));
    assert_eq!(
        std::fs::read_to_string(&info.output).unwrap().trim_end(),
        "started"
    );

    second.kill().unwrap();
    second.wait().unwrap();
}
