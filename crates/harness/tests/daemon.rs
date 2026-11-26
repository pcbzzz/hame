//! End-to-end tests: real `harness` processes against a real daemon, each test in its own
//! temporary HARNESS_HOME (kept short, since socket paths are length-limited).

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use harness_client::{Client, ClientError, ConnectOptions};
use harness_proto::message::StatusResult;
use harness_proto::paths::Paths;

const BIN: &str = env!("CARGO_BIN_EXE_harness");

/// A temporary HARNESS_HOME. Stops any daemon left running when dropped.
struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    fn new() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("h")
            .tempdir_in("/tmp")
            .expect("temp dir");
        Self { dir }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn paths(&self) -> Paths {
        Paths::resolve(|key| (key == "HARNESS_HOME").then(|| self.path().to_path_buf())).unwrap()
    }

    fn socket(&self) -> PathBuf {
        self.paths().socket()
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.args(args)
            .env("HARNESS_HOME", self.path())
            .env_remove("RUST_LOG");
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd(args).output().expect("run harness")
    }

    fn status(&self) -> StatusResult {
        let out = self.run(&["status", "--json"]);
        assert!(
            out.status.success(),
            "status failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).expect("status json")
    }

    /// Starts `harness daemon` in the foreground and waits until its socket exists. The socket
    /// is only created after the lock is taken, so this child is then the running daemon.
    fn spawn_foreground_daemon(&self) -> Child {
        let child = self
            .cmd(&["daemon"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn daemon");
        wait_until(Duration::from_secs(5), || self.socket().exists());
        child
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = self.run(&["daemon", "stop"]);
    }
}

fn wait_until(timeout: Duration, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !condition() {
        assert!(
            Instant::now() < deadline,
            "condition not met within {timeout:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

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
    assert!(home.socket().exists());

    let out = home.run(&["daemon", "stop"]);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "daemon stopped"
    );
    wait_until(Duration::from_secs(5), || !home.socket().exists());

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
        stderr.contains(&format!("already running (pid {})", daemon.id())),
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
    assert!(
        home.socket().exists(),
        "a killed daemon leaves its socket behind"
    );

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
    let home = Home::new();
    home.status();
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let paths = home.paths();
    assert_eq!(mode(&paths.runtime), 0o700);
    assert_eq!(mode(&paths.socket()), 0o600);
    assert_eq!(mode(&paths.lock()), 0o600);
}

#[test]
fn too_long_socket_path_fails_clearly() {
    let base = tempfile::Builder::new()
        .prefix("h")
        .tempdir_in("/tmp")
        .unwrap();
    let long = base.path().join("x".repeat(120));
    std::fs::create_dir_all(&long).unwrap();
    let out = Command::new(BIN)
        .arg("daemon")
        .env("HARNESS_HOME", &long)
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("too long"), "unexpected stderr: {stderr}");
}

#[tokio::test]
async fn unsupported_protocol_version_is_rejected_cleanly() {
    let home = Home::new();
    home.status();
    let mut options = ConnectOptions::new(home.paths(), "test");
    options.protocol_versions = vec![999];
    match Client::connect(options).await {
        Err(ClientError::Rejected(rejected)) => {
            assert_eq!(rejected.supported_protocol_versions, vec![1])
        }
        other => panic!("expected a rejection, got {other:?}"),
    }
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
            tokio::spawn(async move { client.status().await })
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
    use harness_proto::frame;
    use harness_proto::handshake::{Hello, HelloReply};
    use harness_proto::message::{ClientMessage, ErrorCode, Outcome, Request, ServerMessage};
    use interprocess::local_socket::{GenericFilePath, tokio::Stream, tokio::prelude::*};

    let home = Home::new();
    home.status();
    let name = home
        .socket()
        .to_fs_name::<GenericFilePath>()
        .unwrap()
        .into_owned();
    let stream = Stream::connect(name).await.unwrap();
    let (mut rd, mut wr) = tokio::io::split(stream);

    frame::write(&mut wr, &Hello::new("raw-test"))
        .await
        .unwrap();
    assert!(matches!(
        frame::read::<_, HelloReply>(&mut rd).await.unwrap(),
        HelloReply::Welcome(_)
    ));

    let unknown = Request {
        id: 1,
        method: "session.teleport".into(),
        params: serde_json::Value::Null,
    };
    frame::write(&mut wr, &ClientMessage::Request(unknown))
        .await
        .unwrap();
    let ServerMessage::Response(resp) = frame::read(&mut rd).await.unwrap() else {
        panic!()
    };
    assert_eq!(resp.id, 1);
    assert!(matches!(resp.outcome, Outcome::Error(e) if e.code == ErrorCode::UnknownMethod));

    let status = Request {
        id: 2,
        method: "daemon.status".into(),
        params: serde_json::Value::Null,
    };
    frame::write(&mut wr, &ClientMessage::Request(status))
        .await
        .unwrap();
    let ServerMessage::Response(resp) = frame::read(&mut rd).await.unwrap() else {
        panic!()
    };
    assert_eq!(resp.id, 2);
    assert!(matches!(resp.outcome, Outcome::Result(_)));
}
