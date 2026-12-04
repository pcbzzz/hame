//! Helpers shared by the end-to-end tests.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use hame_client::{Client, ConnectOptions, Subscription};
use hame_platform::paths::Paths;
use hame_proto::control::Status;
use serde::de::DeserializeOwned;

pub const BIN: &str = env!("CARGO_BIN_EXE_hame");

/// A temporary HAME_HOME. Stops any daemon left running when dropped.
pub struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    pub fn new() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("h")
            .tempdir_in("/tmp")
            .expect("temp dir");
        Self { dir }
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    pub fn paths(&self) -> Paths {
        Paths::in_folder(self.path())
    }

    /// Makes a folder under the home (for a project or workspace) and returns its canonical
    /// path, which is how the daemon reports it.
    pub fn folder(&self, name: &str) -> PathBuf {
        let dir = self.path().join("folders").join(name);
        std::fs::create_dir_all(&dir).expect("create folder");
        dir.canonicalize().expect("canonical folder")
    }

    pub fn socket(&self) -> PathBuf {
        self.paths().socket().as_path().to_path_buf()
    }

    pub fn cmd(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.args(args)
            .env("HAME_HOME", self.path())
            // Tests must never touch the real keychain.
            .env("HAME_SECRET_STORE", "file")
            .env_remove("RUST_LOG");
        cmd
    }

    pub fn run(&self, args: &[&str]) -> Output {
        self.cmd(args).output().expect("run hame")
    }

    pub fn status(&self) -> Status {
        let out = self.run(&["status", "--json"]);
        assert!(
            out.status.success(),
            "status failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).expect("status json")
    }

    /// A client of the daemon, started by `hame status` if it isn't running.
    pub async fn client(&self) -> Client {
        self.status();
        Client::connect(ConnectOptions::new(self.paths(), "test"))
            .await
            .unwrap()
    }

    /// Starts `hame daemon` in the foreground and waits until its socket exists. The socket
    /// is only created after the lock is taken, so this child is then the running daemon.
    pub fn spawn_foreground_daemon(&self) -> Child {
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

pub fn wait_until(timeout: Duration, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !condition() {
        assert!(
            Instant::now() < deadline,
            "condition not met within {timeout:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The next item on a subscription, failing the test if none arrives within 10 seconds.
pub async fn next<T: DeserializeOwned>(sub: &mut Subscription<T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), sub.next())
        .await
        .expect("subscription stalled")
        .expect("stream ended")
        .expect("stream failed")
}

/// A tiny HTTP server that answers every request with one canned response and records
/// each request's first line and headers.
pub struct FakeHttp {
    pub base_url: String,
    pub requests: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

impl FakeHttp {
    pub fn start(status: u16, body: impl Into<String>) -> Self {
        let body: String = body.into();
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = std::sync::Arc::clone(&requests);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).unwrap_or(0);
                log.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buf[..n]).to_string());
                let reply = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        Self { base_url, requests }
    }
}

/// Waits until something accepts connections on a Unix socket (a leftover socket file
/// from a killed process doesn't count).
#[cfg(unix)]
pub fn wait_connectable(socket: &Path) {
    wait_until(Duration::from_secs(10), || {
        std::os::unix::net::UnixStream::connect(socket).is_ok()
    });
}
