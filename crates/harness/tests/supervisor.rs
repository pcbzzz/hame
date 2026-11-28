//! The real `harness supervisor` process: singleton, idle exit, starting on demand, and
//! recovering after the supervisor itself is killed.

mod common;

use std::process::{Child, Stdio};
use std::time::Duration;

use common::{BIN, Home, wait_until};
use harness_proto::supervisor::{List, ProcessState, Spawn};
use harness_supervisor::SupervisorClient;

fn spawn_supervisor(home: &Home, idle_secs: &str) -> Child {
    let child = home
        .cmd(&["supervisor"])
        .env("HARNESS_SUPERVISOR_IDLE_SECS", idle_secs)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    common::wait_connectable(home.paths().supervisor_socket().as_path());
    child
}

#[cfg(unix)]
fn alive(pid: u32) -> bool {
    rustix::process::Pid::from_raw(pid as i32)
        .is_some_and(|p| rustix::process::test_kill_process(p).is_ok())
}

#[test]
fn a_second_supervisor_refuses_to_start() {
    let home = Home::new();
    let mut first = spawn_supervisor(&home, "600");
    let out = home.cmd(&["supervisor"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(&format!("already running (pid {})", first.id())),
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
    assert!(
        !home.paths().supervisor_socket().as_path().exists(),
        "socket removed on exit"
    );
}

#[tokio::test]
async fn connect_or_start_starts_it_detached() {
    let home = Home::new();
    let client = SupervisorClient::connect_or_start(&home.paths(), std::path::Path::new(BIN))
        .await
        .unwrap();
    assert!(client.call(List {}).await.unwrap().processes.is_empty());
    let pid = client.welcome().server.pid;
    // A second client finds the same supervisor instead of starting another.
    let again = SupervisorClient::connect_or_start(&home.paths(), std::path::Path::new(BIN))
        .await
        .unwrap();
    assert_eq!(again.welcome().server.pid, pid);
    #[cfg(unix)]
    {
        let pid = rustix::process::Pid::from_raw(pid as i32).unwrap();
        let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
    }
}

/// The supervisor is killed while a command runs. The command keeps running (a parent's
/// death doesn't kill children on Unix); the next supervisor identifies it, stops it, and
/// reports it lost, with its output intact.
#[cfg(unix)]
#[tokio::test]
async fn a_new_supervisor_cleans_up_after_a_killed_one() {
    let home = Home::new();
    let mut first = spawn_supervisor(&home, "600");
    let client = SupervisorClient::connect(&home.paths()).await.unwrap();
    let info = client
        .call(Spawn {
            id: "orphan".into(),
            argv: vec![
                "sh".into(),
                "-c".into(),
                "echo started; exec sleep 60".into(),
            ],
            cwd: None,
            env: vec![],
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
    assert_eq!(std::fs::read_to_string(&info.output).unwrap(), "started\n");

    second.kill().unwrap();
    second.wait().unwrap();
}
