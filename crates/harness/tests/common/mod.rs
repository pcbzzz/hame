//! Helpers shared by the end-to-end tests.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use harness_proto::message::StatusResult;
use harness_proto::paths::Paths;

pub const BIN: &str = env!("CARGO_BIN_EXE_harness");

/// A temporary HARNESS_HOME. Stops any daemon left running when dropped.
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
        Paths::resolve(|key| (key == "HARNESS_HOME").then(|| self.path().to_path_buf())).unwrap()
    }

    pub fn socket(&self) -> PathBuf {
        self.paths().socket()
    }

    pub fn cmd(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.args(args)
            .env("HARNESS_HOME", self.path())
            .env_remove("RUST_LOG");
        cmd
    }

    pub fn run(&self, args: &[&str]) -> Output {
        self.cmd(args).output().expect("run harness")
    }

    pub fn status(&self) -> StatusResult {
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
