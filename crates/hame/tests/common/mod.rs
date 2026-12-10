//! Helpers shared by the end-to-end tests.
#![allow(dead_code)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use hame_client::{Client, ConnectOptions, Subscription};
use hame_platform::paths::Paths;
use hame_platform::socket::SocketPath;
use hame_proto::control::Status;
use hame_proto::control::config::ProjectAdd;
use hame_proto::control::session::{SessionCreate, SessionId};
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
            .tempdir_in(short_temp())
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
        dunce::canonicalize(dir).expect("canonical folder")
    }

    /// The home folder of the user the daemon runs as, where their shell profile lives.
    pub fn user(&self) -> PathBuf {
        self.folder("user")
    }

    pub fn socket(&self) -> PathBuf {
        self.paths().socket().as_path().to_path_buf()
    }

    /// Whether a daemon is accepting connections.
    pub fn listening(&self) -> bool {
        connects(&self.paths().socket())
    }

    pub fn cmd(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.args(args)
            .env("HAME_HOME", self.path())
            // Commands snapshot the user's shell: never the real profile, and the same
            // shell everywhere.
            .env("HOME", self.user())
            // The home folder on Windows, where `HOME` isn't read.
            .env("USERPROFILE", self.user())
            .env("SHELL", "/bin/bash")
            // A supervisor left idle exits soon, so the home can be removed.
            .env("HAME_SUPERVISOR_IDLE_SECS", "1")
            // Tests must never touch the real keychain.
            .env("HAME_SECRET_STORE", "file")
            // Tests never reach iroh's relays or address lookup.
            .env("HAME_NETWORK", "local")
            .env_remove("RUST_LOG");
        cmd
    }

    pub fn run(&self, args: &[&str]) -> Output {
        self.cmd(args).output().expect("run hame")
    }

    /// Sets Git Bash in the global config on Windows, as a user would. Without it every
    /// command test fails at whatever step first misses the shell, never saying why.
    pub fn use_git_bash(&self) {
        if cfg!(windows) {
            let bash = std::env::var("HAME_TEST_GIT_BASH")
                .expect("set HAME_TEST_GIT_BASH to Git Bash's bash.exe to run these tests");
            let config = self.paths().config.join("config.toml");
            let before = std::fs::read_to_string(&config).unwrap_or_default();
            std::fs::create_dir_all(&self.paths().config).unwrap();
            std::fs::write(&config, format!("{before}[shell]\ngit_bash = '{bash}'\n")).unwrap();
        }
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
        wait_until(Duration::from_secs(5), || self.listening());
        child
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = self.run(&["daemon", "stop"]);
        // Windows can't remove a folder while a process has a file in it open, and the
        // supervisor lingers until it has been idle a second.
        let deadline = Instant::now() + Duration::from_secs(10);
        while std::fs::remove_dir_all(self.path()).is_err()
            && self.path().exists()
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(100));
        }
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

/// Reads a whole HTTP request, head and body. Closing a socket with unread input resets
/// the connection on Windows, and the client loses the reply.
fn read_request(stream: &mut std::net::TcpStream) -> Vec<u8> {
    use std::io::Read;

    let mut request = Vec::new();
    let mut byte = [0u8; 1];
    while !request.ends_with(b"\r\n\r\n") && stream.read_exact(&mut byte).is_ok() {
        request.push(byte[0]);
    }
    let length = String::from_utf8_lossy(&request)
        .to_lowercase()
        .lines()
        .find_map(|line| line.strip_prefix("content-length:").map(str::to_string))
        .map_or(0, |n| n.trim().parse().unwrap());
    let mut body = vec![0u8; length];
    if stream.read_exact(&mut body).is_ok() {
        request.extend(body);
    }

    request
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
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = std::sync::Arc::clone(&requests);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let request = read_request(&mut stream);
                log.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&request).to_string());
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

/// A temporary folder short enough for Unix socket paths (macOS's `TMPDIR` isn't); Windows
/// pipe names don't depend on the folder's length.
pub fn short_temp() -> PathBuf {
    if cfg!(unix) {
        PathBuf::from("/tmp")
    } else {
        std::env::temp_dir()
    }
}

/// Waits until something accepts connections on a local socket.
pub fn wait_connectable(socket: &SocketPath) {
    wait_until(Duration::from_secs(10), || connects(socket));
}

/// Whether something accepts connections on a local socket (a leftover socket file from a
/// killed process doesn't count). Runs on a thread of its own, so async tests can call it.
fn connects(socket: &SocketPath) -> bool {
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(socket.connect())
                    .is_ok()
            })
            .join()
            .unwrap()
    })
}

/// Adds an `anthropic` provider pointed at a fake API.
pub fn add_provider(home: &Home, url: &str) {
    let mut child = home
        .cmd(&["provider", "add", "anthropic", "--url", url, "--no-verify"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "sk-ant-test-key").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A client and a new session in an added project, `folders/project`.
pub async fn session(home: &Home) -> (Client, SessionId) {
    let client = Client::connect(ConnectOptions::new(home.paths(), "test"))
        .await
        .unwrap();
    let project = home.folder("project").display().to_string();
    client
        .call(ProjectAdd {
            path: project.clone(),
        })
        .await
        .unwrap();
    let session = client
        .call(SessionCreate {
            title: None,
            working_dir: project,
        })
        .await
        .unwrap();
    (client, session.id)
}

/// A fake Anthropic API that answers each Messages request with the next scripted
/// response, then with a plain text reply; model list requests get an empty list.
pub struct ScriptedApi {
    pub base_url: String,
}

impl ScriptedApi {
    pub fn start(responses: Vec<String>) -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let mut responses = responses.into_iter();
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let request = read_request(&mut stream);
                let body = match request.starts_with(b"GET ") {
                    true => r#"{"data":[],"has_more":false}"#.to_string(),
                    false => responses.next().unwrap_or_else(|| TEXT_REPLY.to_string()),
                };
                let reply = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        Self { base_url }
    }
}

/// A real Anthropic text reply, recorded by `crates/llm/examples/record.rs`.
pub const TEXT_REPLY: &str = include_str!("../../../llm/tests/fixtures/anthropic/text.sse");

/// A streamed Anthropic response that calls `tool` once with `input` (JSON).
pub fn tool_call(id: &str, tool: &str, input: &str) -> String {
    let input = serde_json::to_string(input).unwrap();
    [
        r#"event: message_start
data: {"type":"message_start","message":{"model":"m","id":"msg","type":"message","role":"assistant","content":[],"stop_reason":null,"usage":{"input_tokens":1,"output_tokens":1}}}"#.to_string(),
        format!(r#"event: content_block_start
data: {{"type":"content_block_start","index":0,"content_block":{{"type":"tool_use","id":"{id}","name":"{tool}","input":{{}}}}}}"#),
        format!(r#"event: content_block_delta
data: {{"type":"content_block_delta","index":0,"delta":{{"type":"input_json_delta","partial_json":{input}}}}}"#),
        r#"event: content_block_stop
data: {"type":"content_block_stop","index":0}"#.to_string(),
        r#"event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":5}}"#.to_string(),
        r#"event: message_stop
data: {"type":"message_stop"}"#.to_string(),
    ]
    .join("\n\n")
        + "\n\n"
}

/// Who may open `path` on Windows, as PowerShell reads its DACL: whether inherited entries
/// are cut off, then the SIDs let in, this user's as `me` and inherited entries as
/// `inherited`. A private file or folder gives `True S-1-5-18,me`. A pipe (`\\.\pipe\...`)
/// is read through a client connection: `Get-Acl` can't open pipes.
#[cfg(windows)]
pub fn access(path: &Path) -> String {
    const SCRIPT: &str = r#"
        $path = $env:HAME_ACL_PATH
        if ($path.StartsWith('\\.\pipe\')) {
            $pipe = New-Object System.IO.Pipes.NamedPipeClientStream('.', $path.Substring(9),
                [System.IO.Pipes.PipeAccessRights]::ReadWrite, [System.IO.Pipes.PipeOptions]::None,
                [System.Security.Principal.TokenImpersonationLevel]::None,
                [System.IO.HandleInheritability]::None)
            $pipe.Connect(5000)
            $acl = $pipe.GetAccessControl()
            $pipe.Dispose()
        } else {
            $acl = Get-Acl -LiteralPath $path
        }
        $me = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
        $acl.AreAccessRulesProtected
        $acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier]) | ForEach-Object {
            if ($_.IsInherited) { 'inherited' }
            elseif ($_.IdentityReference.Value -eq $me) { 'me' }
            else { $_.IdentityReference.Value }
        }
    "#;
    let out = Command::new(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT])
        .env("HAME_ACL_PATH", path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let out = String::from_utf8_lossy(&out.stdout);
    let mut lines = out.lines().map(str::trim);
    let protected = lines.next().unwrap_or_default().to_string();
    let mut who: Vec<&str> = lines.filter(|line| !line.is_empty()).collect();
    who.sort_unstable();
    who.dedup();

    format!("{protected} {}", who.join(","))
}
