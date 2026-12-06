//! End-to-end tests: real `hame` processes against a real daemon, each test in its own
//! temporary HAME_HOME (kept short, since socket paths are length-limited).

mod common;

use std::time::Duration;

use common::{Home, wait_until};
use hame_client::{Client, ClientError, ConnectOptions};
use hame_proto::control::DaemonStatus;

#[test]
fn status_auto_starts_the_daemon_and_stop_cleans_up() {
    let home = Home::new();
    let first = home.status();
    let second = home.status();
    assert_eq!(
        first.pid, second.pid,
        "second status should reach the same daemon"
    );
    assert_eq!(first.protocol_version, 1);
    assert!(home.listening());

    let out = home.run(&["daemon", "stop"]);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "daemon stopped"
    );
    wait_until(Duration::from_secs(5), || !home.listening());

    let out = home.run(&["daemon", "stop"]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "daemon is not running"
    );
}

#[test]
fn a_second_daemon_refuses_to_start() {
    let home = Home::new();
    let mut daemon = home.spawn_foreground_daemon();

    let out = home.run(&["daemon"]);
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("a daemon is already running"),
        "unexpected stderr: {stderr}"
    );

    assert!(home.run(&["daemon", "stop"]).status.success());
    assert!(daemon.wait().unwrap().success());
}

#[test]
fn recovers_after_the_daemon_is_killed() {
    let home = Home::new();
    let mut daemon = home.spawn_foreground_daemon();
    let old_pid = daemon.id();
    daemon.kill().unwrap(); // SIGKILL: no chance to clean up
    daemon.wait().unwrap();
    // A Windows pipe goes with its process; a Unix socket file stays.
    if cfg!(unix) {
        assert!(
            home.socket().exists(),
            "a killed daemon leaves its socket behind"
        );
    }

    let status = home.status();
    assert_ne!(status.pid, old_pid, "a new daemon should have started");
}

#[test]
fn concurrent_auto_starts_end_with_one_daemon() {
    let home = Home::new();
    let pids: Vec<u32> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..10).map(|_| scope.spawn(|| home.status().pid)).collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    assert!(
        pids.windows(2).all(|w| w[0] == w[1]),
        "expected one daemon, got pids {pids:?}"
    );
}

#[cfg(unix)]
#[test]
fn runtime_files_are_private() {
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    let home = Home::new();
    home.status();
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let paths = home.paths();
    assert_eq!(mode(&paths.runtime), 0o700);
    assert_eq!(mode(paths.socket().as_path()), 0o600);
    assert_eq!(mode(&paths.lock()), 0o600);
}

#[cfg(windows)]
#[test]
fn runtime_files_and_the_pipe_are_private() {
    let home = Home::new();
    home.status();
    let paths = home.paths();
    let pipe = std::path::PathBuf::from(format!(r"\\.\pipe\{}", paths.socket().pipe_name()));

    assert_eq!(common::access(&paths.runtime), "True S-1-5-18,me");
    assert_eq!(common::access(&paths.lock()), "True S-1-5-18,me");
    assert_eq!(common::access(&pipe), "True S-1-5-18,me");
}

#[cfg(unix)]
#[test]
fn too_long_socket_path_fails_clearly() {
    use common::BIN;
    use std::process::Command;

    let base = tempfile::Builder::new()
        .prefix("h")
        .tempdir_in("/tmp")
        .unwrap();
    let long = base.path().join("x".repeat(120));
    std::fs::create_dir_all(&long).unwrap();
    let out = Command::new(BIN)
        .arg("daemon")
        .env("HAME_HOME", &long)
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("too long"), "unexpected stderr: {stderr}");
}

#[tokio::test]
async fn connecting_without_auto_start_reports_not_running() {
    let home = Home::new();
    match Client::connect(ConnectOptions::new(home.paths(), "test")).await {
        Err(ClientError::NotRunning) => {}
        other => panic!("expected NotRunning, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_calls_on_one_connection() {
    let home = Home::new();
    home.status();
    let client = std::sync::Arc::new(
        Client::connect(ConnectOptions::new(home.paths(), "test"))
            .await
            .unwrap(),
    );
    let tasks: Vec<_> = (0..50)
        .map(|_| {
            let client = std::sync::Arc::clone(&client);
            tokio::spawn(async move { client.call(DaemonStatus {}).await })
        })
        .collect();
    for task in tasks {
        let status = task.await.unwrap().expect("status call");
        assert_eq!(status.protocol_version, 1);
    }
}

/// Unknown methods get an error for that request only; the connection keeps working.
#[cfg(unix)]
#[tokio::test]
async fn unknown_method_keeps_the_connection_open() {
    use hame_proto::control::Control;
    use hame_proto::rpc::frame::{FrameReader, FrameWriter};
    use hame_proto::rpc::handshake::{Hello, HelloReply};
    use hame_proto::rpc::message::{ClientMessage, ErrorCode, Outcome, Request, ServerMessage};
    use interprocess::local_socket::{GenericFilePath, tokio::Stream, tokio::prelude::*};

    let home = Home::new();
    home.status();
    let name = home
        .socket()
        .to_fs_name::<GenericFilePath>()
        .unwrap()
        .into_owned();
    let stream = Stream::connect(name).await.unwrap();
    let (rd, wr) = tokio::io::split(stream);
    let (mut rd, mut wr) = (FrameReader::new(rd), FrameWriter::new(wr));

    wr.write(&Hello::new::<Control>("raw-test")).await.unwrap();
    assert!(matches!(
        rd.read::<HelloReply>().await.unwrap(),
        HelloReply::Welcome(_)
    ));

    let unknown = Request {
        id: 1,
        method: "session.teleport".into(),
        params: serde_json::Value::Null,
    };
    wr.write(&ClientMessage::Request(unknown)).await.unwrap();
    let ServerMessage::Response(resp) = rd.read().await.unwrap() else {
        panic!()
    };
    assert_eq!(resp.id, 1);
    assert!(matches!(resp.outcome, Outcome::Error(e) if e.code == ErrorCode::UnknownMethod));

    let status = Request {
        id: 2,
        method: "daemon.status".into(),
        params: serde_json::Value::Null,
    };
    wr.write(&ClientMessage::Request(status)).await.unwrap();
    let ServerMessage::Response(resp) = rd.read().await.unwrap() else {
        panic!()
    };
    assert_eq!(resp.id, 2);
    assert!(matches!(resp.outcome, Outcome::Result(_)));
}
