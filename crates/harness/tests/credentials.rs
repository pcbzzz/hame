//! End-to-end tests for credential storage. Every test uses the file secret store (set by
//! `Home::cmd`), so the real keychain is never touched.

mod common;

use std::io::Write;
use std::process::{Output, Stdio};

use common::{FakeHttp, Home};
use harness_proto::control::credential::CredentialInfo;

const KEY_A: &str = "sk-ant-test-key-A-1234WXYZ";
const KEY_B: &str = "sk-ant-test-key-B-9999ABCD";

/// Starts the daemon with key checks pointed at `base_url` (env is inherited by the
/// daemon from the command that starts it).
fn start_daemon(home: &Home, base_url: &str) {
    let out = home
        .cmd(&["status"])
        .env("HARNESS_ANTHROPIC_BASE_URL", base_url)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn add(home: &Home, key: &str, extra: &[&str]) -> Output {
    let mut args = vec!["credential", "add", "anthropic"];
    args.extend_from_slice(extra);
    let mut child = home
        .cmd(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "{key}").unwrap();
    child.wait_with_output().unwrap()
}

fn list(home: &Home) -> Vec<CredentialInfo> {
    let out = home.run(&["credential", "list", "--json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).to_string()
}

#[test]
fn add_list_default_and_remove() {
    let home = Home::new();
    let a = add(&home, KEY_A, &["--label", "personal", "--no-verify"]);
    assert!(a.status.success(), "{}", stderr(&a));
    assert!(String::from_utf8_lossy(&a.stdout).contains("(default)"));
    let b = add(&home, KEY_B, &["--no-verify"]);
    assert!(b.status.success(), "{}", stderr(&b));

    let creds = list(&home);
    assert_eq!(creds.len(), 2);
    let first = creds.iter().find(|c| c.hint == "WXYZ").unwrap();
    let second = creds.iter().find(|c| c.hint == "ABCD").unwrap();
    assert!(first.is_default && !second.is_default);
    assert_eq!(first.label.as_deref(), Some("personal"));
    assert_eq!(first.provider, "anthropic");

    let table = home.run(&["credential", "list"]);
    let table = String::from_utf8_lossy(&table.stdout);
    assert!(table.contains("…WXYZ"));
    assert!(!table.contains(KEY_A) && !table.contains(KEY_B));

    assert!(
        home.run(&["credential", "default", &second.id])
            .status
            .success()
    );
    let creds = list(&home);
    assert!(creds.iter().find(|c| c.id == second.id).unwrap().is_default);
    assert!(!creds.iter().find(|c| c.id == first.id).unwrap().is_default);

    // Removing the default promotes the remaining one.
    assert!(
        home.run(&["credential", "remove", &second.id])
            .status
            .success()
    );
    let creds = list(&home);
    assert_eq!(creds.len(), 1);
    assert!(creds[0].is_default);

    let missing = home.run(&["credential", "remove", "anthropic-000000"]);
    assert!(!missing.status.success());
    assert!(stderr(&missing).contains("not found"));
}

#[test]
fn secrets_never_leak_into_output_logs_or_the_database() {
    let home = Home::new();
    let out = add(&home, KEY_A, &["--no-verify"]);
    assert!(out.status.success());
    assert!(!String::from_utf8_lossy(&out.stdout).contains(KEY_A));
    assert!(!stderr(&out).contains(KEY_A));

    let paths = home.paths();
    for file in ["harness.db", "harness.db-wal", "harness.db-shm"] {
        let path = paths.data.join(file);
        if let Ok(bytes) = std::fs::read(&path) {
            assert!(
                !bytes.windows(KEY_A.len()).any(|w| w == KEY_A.as_bytes()),
                "secret found in {}",
                path.display()
            );
        }
    }
    let log = std::fs::read_to_string(paths.daemon_log()).unwrap_or_default();
    assert!(!log.contains(KEY_A), "secret found in the daemon log");

    // It's in the private secrets file, and only there.
    let secrets = paths.data.join("credentials.json");
    assert!(std::fs::read_to_string(&secrets).unwrap().contains(KEY_A));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&secrets), 0o600);
        assert_eq!(mode(&paths.data), 0o700, "session data is private");
        assert_eq!(mode(&paths.state), 0o700, "logs are private");
    }

    // Removing the credential removes the secret.
    let id = list(&home)[0].id.clone();
    assert!(home.run(&["credential", "remove", &id]).status.success());
    assert!(!std::fs::read_to_string(&secrets).unwrap().contains(KEY_A));
}

#[test]
fn keys_are_checked_with_the_free_models_call() {
    let home = Home::new();
    let api = FakeHttp::start(200, r#"{"data":[],"has_more":false}"#);
    start_daemon(&home, &api.base_url);

    let out = add(&home, KEY_A, &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let requests = api.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].starts_with("GET /v1/models?limit=1 "),
        "{}",
        requests[0]
    );
    assert!(
        requests[0]
            .to_ascii_lowercase()
            .contains(&format!("x-api-key: {}", KEY_A.to_ascii_lowercase()))
    );
}

#[test]
fn rejected_keys_are_not_stored() {
    let home = Home::new();
    let api = FakeHttp::start(
        401,
        r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#,
    );
    start_daemon(&home, &api.base_url);

    let out = add(&home, KEY_A, &[]);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("rejected the key"),
        "{}",
        stderr(&out)
    );
    assert!(list(&home).is_empty());
}

#[test]
fn unreachable_provider_is_not_a_rejection() {
    let home = Home::new();
    // A port nothing listens on.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    start_daemon(&home, &url);

    let out = add(&home, KEY_A, &[]);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("couldn't check the key"),
        "{}",
        stderr(&out)
    );
    assert!(list(&home).is_empty());
}

#[test]
fn bad_input_is_rejected() {
    let home = Home::new();
    let empty = add(&home, "   ", &["--no-verify"]);
    assert!(!empty.status.success());
    assert!(stderr(&empty).contains("no key"));

    let mut unknown = home
        .cmd(&["credential", "add", "acme", "--no-verify"])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(unknown.stdin.take().unwrap(), "{KEY_A}").unwrap();
    let out = unknown.wait_with_output().unwrap();
    assert!(!out.status.success());
    assert!(stderr(&out).contains("unknown provider"));
    assert!(list(&home).is_empty());
}
