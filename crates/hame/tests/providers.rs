//! End-to-end tests for providers. Every test uses the file secret store (set by
//! `Home::cmd`), so the real keychain is never touched.

mod common;

use std::io::Write;
use std::process::{Output, Stdio};

use common::{FakeHttp, Home};
use hame_proto::control::provider::{ProviderInfo, ProviderType};

const KEY_A: &str = "sk-ant-test-key-A-1234WXYZ";
const KEY_B: &str = "sk-ant-test-key-B-9999ABCD";

/// `hame provider add anthropic <extra>` with `key` piped in.
fn add(home: &Home, key: &str, extra: &[&str]) -> Output {
    let mut args = vec!["provider", "add", "anthropic"];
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

fn list(home: &Home) -> Vec<ProviderInfo> {
    let out = home.run(&["provider", "list", "--json"]);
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

/// Models name their provider, so names must stay unique, and removal goes by name.
#[test]
fn providers_are_added_under_unique_names_and_removed_by_name() {
    let home = Home::new();
    let a = add(&home, KEY_A, &["--no-verify"]);
    assert!(a.status.success(), "{}", stderr(&a));
    let b = add(&home, KEY_B, &["--name", "claude-max", "--no-verify"]);
    assert!(b.status.success(), "{}", stderr(&b));
    let taken = add(&home, KEY_B, &["--no-verify"]);

    assert!(!taken.status.success());
    assert!(
        stderr(&taken).contains("already exists"),
        "{}",
        stderr(&taken)
    );
    let providers = list(&home);
    let names: Vec<_> = providers.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["anthropic", "claude-max"]);
    assert!(
        providers
            .iter()
            .all(|p| p.provider_type == ProviderType::Anthropic)
    );
    assert_eq!(providers[0].hint.as_deref(), Some("WXYZ"));
    let table = home.run(&["provider", "list"]);
    let table = String::from_utf8_lossy(&table.stdout);
    assert!(table.contains("…WXYZ"));
    assert!(!table.contains(KEY_A) && !table.contains(KEY_B));

    assert!(
        home.run(&["provider", "remove", "claude-max"])
            .status
            .success()
    );
    assert_eq!(list(&home).len(), 1);
    let missing = home.run(&["provider", "remove", "claude-max"]);
    assert!(!missing.status.success());
    assert!(
        stderr(&missing).contains("no provider named"),
        "{}",
        stderr(&missing)
    );
}

#[test]
fn secrets_never_leak_into_output_logs_or_the_database() {
    let home = Home::new();
    let out = add(&home, KEY_A, &["--no-verify"]);
    assert!(out.status.success());
    assert!(!String::from_utf8_lossy(&out.stdout).contains(KEY_A));
    assert!(!stderr(&out).contains(KEY_A));

    let paths = home.paths();
    for file in ["hame.db", "hame.db-wal", "hame.db-shm"] {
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
    #[cfg(windows)]
    for path in [&secrets, &paths.data, &paths.state] {
        assert_eq!(
            common::access(path),
            "True S-1-5-18,me",
            "{}",
            path.display()
        );
    }

    // Removing the provider removes the secret.
    assert!(
        home.run(&["provider", "remove", "anthropic"])
            .status
            .success()
    );
    assert!(!std::fs::read_to_string(&secrets).unwrap().contains(KEY_A));
}

#[test]
fn keys_are_checked_with_the_free_models_call() {
    let home = Home::new();
    let api = FakeHttp::start(200, r#"{"data":[],"has_more":false}"#);
    home.status();

    let out = add(&home, KEY_A, &["--url", &api.base_url]);
    assert!(out.status.success(), "{}", stderr(&out));
    // The check, then fetching the model list now that it's added.
    let requests = api.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(
        requests[0].starts_with("GET /v1/models?limit=1 "),
        "{}",
        requests[0]
    );
    assert!(
        requests[1].starts_with("GET /v1/models?limit=1000 "),
        "{}",
        requests[1]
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
    home.status();

    let out = add(&home, KEY_A, &["--url", &api.base_url]);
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
    home.status();

    let out = add(&home, KEY_A, &["--url", &url]);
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

    // A `/` in a name would make `name/model` ambiguous.
    let slashed = add(&home, KEY_A, &["--name", "a/b", "--no-verify"]);
    assert!(!slashed.status.success());
    assert!(
        stderr(&slashed).contains("can't be a provider name"),
        "{}",
        stderr(&slashed)
    );

    let mut unknown = home
        .cmd(&["provider", "add", "acme", "--no-verify"])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(unknown.stdin.take().unwrap(), "{KEY_A}").unwrap();
    let out = unknown.wait_with_output().unwrap();
    assert!(!out.status.success());
    assert!(stderr(&out).contains("unknown provider type"));
    assert!(list(&home).is_empty());
}
