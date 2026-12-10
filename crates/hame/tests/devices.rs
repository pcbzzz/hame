//! Your devices: starting a network and pairing, through the daemon's calls, between real
//! daemons on iroh's local network mode.

mod common;

use std::collections::BTreeSet;
use std::time::Duration;

use common::{Home, next};
use hame_client::{Client, ClientError, ConnectOptions};
use hame_identity::{
    AdminSigner, Change, Device, DeviceKind, OpId, Operation, SoftwareKey, from_text, to_text,
};
use hame_proto::control::DaemonStatus;
use hame_proto::control::config::{ProjectAdd, ProjectList, WorkspaceAdd};
use hame_proto::control::device::{
    DeviceRevoke, DeviceStatus, Devices, Invitation, NetworkCreate, NetworkJoin, PairApprove,
    PairInvite,
};
use hame_proto::control::directory::{Directory, DirectoryList};
use hame_proto::control::provider::{ProviderAdd, ProviderType, Secret};
use hame_proto::control::session::SessionCreate;
use hame_proto::control::sync::{ProjectSend, Synced};
use hame_proto::rpc::client::Error;
use hame_proto::rpc::message::ErrorCode;

#[tokio::test]
async fn a_link_adds_the_device_that_uses_it_and_refuses_a_second_use() {
    let (inviter, joiner, latecomer) = (Home::new(), Home::new(), Home::new());
    let (inviting, joining) = (inviter.client().await, joiner.client().await);
    let late = latecomer.client().await;

    let admin = SoftwareKey::generate();
    start_network(&inviting, &admin).await;

    let (link, codes) = pair(&inviting, &joining, &admin).await;
    let mut second = late.stream(join_with(&link)).await.unwrap();
    next(&mut second).await;
    let refused = ended(second.next()).await;

    assert_eq!(codes.0, codes.1);
    let (on_inviter, on_joiner) = (devices(&inviting).await, devices(&joining).await);
    assert_eq!(on_inviter.user, on_joiner.user);
    assert_eq!(names(&on_inviter), names(&on_joiner));
    assert_eq!(on_joiner.devices.len(), 2);
    assert!(
        matches!(&refused, Some(Err(Error::Remote(e))) if e.code == ErrorCode::Forbidden),
        "a second use wasn't refused: {refused:?}"
    );
}

#[tokio::test]
async fn a_paired_node_is_reached_through_the_tunnel_but_not_for_local_only_calls() {
    let (inviter, joiner, stranger) = (Home::new(), Home::new(), Home::new());
    let (inviting, joining) = (inviter.client().await, joiner.client().await);
    let admin = SoftwareKey::generate();
    start_network(&inviting, &admin).await;
    pair(&inviting, &joining, &admin).await;
    let inviter_key = devices(&inviting).await.key;

    let through = Client::connect(ConnectOptions::new(joiner.paths(), "test").node(&inviter_key))
        .await
        .unwrap();
    let status = through.call(DaemonStatus {}).await.unwrap();
    let add = through.call(ProviderAdd {
        provider_type: ProviderType::Anthropic,
        name: None,
        url: None,
        secret: Some(Secret::new("sk-test")),
        verify: false,
    });
    let add = add.await;
    stranger.client().await;
    let outside =
        Client::connect(ConnectOptions::new(stranger.paths(), "test").node(&inviter_key)).await;

    assert_eq!(status.pid, inviter.status().pid);
    assert!(
        matches!(&add, Err(Error::Remote(e)) if e.code == ErrorCode::Forbidden),
        "a provider was added from another node: {add:?}"
    );
    assert!(
        matches!(outside, Err(ClientError::Tunnel(_))),
        "a node outside the network got a tunnel: {outside:?}"
    );
}

#[tokio::test]
async fn a_node_that_was_down_learns_of_a_device_added_meanwhile() {
    let (first, second, third) = (Home::new(), Home::new(), Home::new());
    let admin = SoftwareKey::generate();
    let (on_first, on_third) = (first.client().await, third.client().await);
    start_network(&on_first, &admin).await;
    pair(&on_first, &second.client().await, &admin).await;
    second.run(&["daemon", "stop"]);

    pair(&on_first, &on_third, &admin).await;
    let on_second = second.client().await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while devices(&on_second).await.devices.len() < 3 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    assert_eq!(
        keys(&devices(&on_second).await),
        keys(&devices(&on_first).await)
    );
}

#[tokio::test]
async fn a_device_added_on_one_node_reaches_the_others_while_they_run() {
    let (first, second, third) = (Home::new(), Home::new(), Home::new());
    let admin = SoftwareKey::generate();
    let (on_first, on_second) = (first.client().await, second.client().await);
    start_network(&on_first, &admin).await;
    pair(&on_first, &on_second, &admin).await;

    pair(&on_first, &third.client().await, &admin).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while devices(&on_second).await.devices.len() < 3 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    assert_eq!(
        keys(&devices(&on_second).await),
        keys(&devices(&on_first).await)
    );
}

#[tokio::test]
async fn a_session_started_on_one_node_is_listed_on_another() {
    let (first, second) = (Home::new(), Home::new());
    let admin = SoftwareKey::generate();
    let (on_first, on_second) = (first.client().await, second.client().await);
    start_network(&on_first, &admin).await;
    pair(&on_first, &on_second, &admin).await;
    let project = second.folder("app");
    on_second
        .call(ProjectAdd {
            path: project.display().to_string(),
        })
        .await
        .unwrap();

    let session = on_second
        .call(SessionCreate {
            title: Some("on the second node".into()),
            working_dir: project.display().to_string(),
        })
        .await
        .unwrap();
    let second_key = devices(&on_second).await.key;
    let listed = |directory: &Directory| {
        directory
            .nodes
            .iter()
            .find(|n| n.key == second_key)
            .is_some_and(|n| n.online && n.info.sessions.iter().any(|s| s.id == session.id))
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let mut directory = on_first.call(DirectoryList {}).await.unwrap();
    while !listed(&directory) && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
        directory = on_first.call(DirectoryList {}).await.unwrap();
    }

    assert!(listed(&directory), "{directory:#?}");
}

#[tokio::test]
async fn a_project_is_cloned_from_another_node_through_its_hame_remote() {
    let (first, second) = (Home::new(), Home::new());
    let admin = SoftwareKey::generate();
    let (on_first, on_second) = (first.client().await, second.client().await);
    start_network(&on_first, &admin).await;
    pair(&on_first, &on_second, &admin).await;
    let project = first.folder("app");
    std::fs::write(project.join("notes.txt"), "from the first node\n").unwrap();
    for args in [
        &["init", "-q"][..],
        &["add", "."],
        &["commit", "-qm", "first"],
    ] {
        git(&first, &project).args(args).status().unwrap();
    }
    let added = on_first
        .call(ProjectAdd {
            path: project.display().to_string(),
        })
        .await
        .unwrap();

    let url = format!("hame://{}/{}", devices(&on_first).await.key, added.id);
    let into = second.folder("copies");
    // Kept as committed: Git for Windows turns line endings to CRLF on checkout by default.
    let cloned = git(&second, &into)
        .args(["-c", "core.autocrlf=false", "clone", "-q", &url, "app"])
        .output()
        .unwrap();

    assert!(
        cloned.status.success(),
        "{}",
        String::from_utf8_lossy(&cloned.stderr)
    );
    let copied = std::fs::read_to_string(into.join("app/notes.txt")).unwrap();
    assert_eq!(copied, "from the first node\n");
}

#[tokio::test]
async fn a_first_sync_copies_the_working_tree_and_keeps_the_project_id_but_not_ignored_files() {
    let (source, target) = synced_pair().await;
    std::fs::write(source.dir.join("notes.txt"), "edited, not committed\n").unwrap();
    std::fs::write(source.dir.join("new.txt"), "untracked\n").unwrap();
    std::fs::write(source.dir.join("secret.env"), "ignored\n").unwrap();

    let synced = source.send(&target).await.unwrap();

    assert!(synced.first_copy);
    let copy = std::path::Path::new(&synced.path);
    assert_eq!(read(copy, "notes.txt"), "edited, not committed\n");
    assert_eq!(read(copy, "new.txt"), "untracked\n");
    assert!(
        !copy.join("secret.env").exists(),
        "an ignored file was copied"
    );
    assert_eq!(
        git_out(&target.home, copy, &["rev-parse", "HEAD"]),
        source.head()
    );
    assert_eq!(
        git_out(&target.home, copy, &["status", "--porcelain"]),
        " M notes.txt\n?? new.txt"
    );
    let projects = target.client.call(ProjectList {}).await.unwrap().projects;
    assert!(
        projects
            .iter()
            .any(|p| p.id == source.id && p.path == synced.path),
        "{projects:?}"
    );
}

#[tokio::test]
async fn a_second_sync_brings_new_commits_and_removes_files_deleted_on_the_source() {
    let (source, target) = synced_pair().await;
    std::fs::write(source.dir.join("gone.txt"), "soon deleted\n").unwrap();
    let synced = source.send(&target).await.unwrap();
    std::fs::remove_file(source.dir.join("gone.txt")).unwrap();
    std::fs::write(source.dir.join("notes.txt"), "second commit\n").unwrap();
    git(&source.home, &source.dir)
        .args(["commit", "-qam", "second"])
        .status()
        .unwrap();

    let again = source.send(&target).await.unwrap();

    let copy = std::path::Path::new(&synced.path);
    assert!(!again.first_copy);
    assert!(
        !copy.join("gone.txt").exists(),
        "a file deleted on the source is still there"
    );
    assert_eq!(read(copy, "notes.txt"), "second commit\n");
    assert_eq!(
        git_out(&target.home, copy, &["rev-parse", "HEAD"]),
        source.head()
    );
    assert_eq!(git_out(&target.home, copy, &["status", "--porcelain"]), "");
}

#[tokio::test]
async fn a_sync_refuses_a_copy_changed_since_the_last_and_leaves_it_as_it_was() {
    let (source, target) = synced_pair().await;
    let synced = source.send(&target).await.unwrap();
    let copy = std::path::Path::new(&synced.path);
    std::fs::write(copy.join("notes.txt"), "edited on the target\n").unwrap();
    std::fs::write(source.dir.join("notes.txt"), "edited on the source\n").unwrap();

    let refused = source.send(&target).await;

    match refused {
        Err(Error::Remote(e)) => assert_eq!(e.code, ErrorCode::Conflict, "{}", e.message),
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert_eq!(read(copy, "notes.txt"), "edited on the target\n");
}

#[tokio::test]
async fn a_sync_refuses_to_move_a_branch_with_commits_made_on_the_target() {
    let (source, target) = synced_pair().await;
    let synced = source.send(&target).await.unwrap();
    let copy = std::path::Path::new(&synced.path);
    git_out(&target.home, copy, &["checkout", "-qb", "feature"]);
    std::fs::write(copy.join("notes.txt"), "committed on the target\n").unwrap();
    git_out(&target.home, copy, &["commit", "-qam", "target's"]);
    let theirs = git_out(&target.home, copy, &["rev-parse", "feature"]);
    git_out(&target.home, copy, &["checkout", "-q", "-"]);
    git_out(&source.home, &source.dir, &["checkout", "-qb", "feature"]);
    std::fs::write(source.dir.join("notes.txt"), "committed on the source\n").unwrap();
    git_out(&source.home, &source.dir, &["commit", "-qam", "source's"]);

    let refused = source.send(&target).await;

    match refused {
        Err(Error::Remote(e)) => assert_eq!(e.code, ErrorCode::Conflict, "{}", e.message),
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert_eq!(
        git_out(&target.home, copy, &["rev-parse", "feature"]),
        theirs
    );
}

/// A node with a committed git project, paired with a node that has a workspace.
struct Source {
    home: Home,
    client: Client,
    dir: std::path::PathBuf,
    id: hame_proto::control::config::ProjectId,
}

struct Target {
    home: Home,
    client: Client,
    key: String,
}

impl Source {
    async fn send(&self, target: &Target) -> Result<Synced, Error> {
        let send = ProjectSend {
            project: self.id.to_string(),
            to: target.key.clone(),
        };

        self.client.call(send).await
    }

    fn head(&self) -> String {
        git_out(&self.home, &self.dir, &["rev-parse", "HEAD"])
    }
}

async fn synced_pair() -> (Source, Target) {
    let (first, second) = (Home::new(), Home::new());
    let admin = SoftwareKey::generate();
    let (on_first, on_second) = (first.client().await, second.client().await);
    start_network(&on_first, &admin).await;
    pair(&on_first, &on_second, &admin).await;

    let dir = first.folder("app");
    std::fs::write(dir.join("notes.txt"), "committed\n").unwrap();
    std::fs::write(dir.join(".gitignore"), "*.env\n").unwrap();
    for args in [
        &["init", "-q"][..],
        &["add", "."],
        &["commit", "-qm", "first"],
    ] {
        git(&first, &dir).args(args).status().unwrap();
    }
    let path = dir.display().to_string();
    let id = on_first.call(ProjectAdd { path }).await.unwrap().id;
    let workspace = second.folder("workspace").display().to_string();
    on_second
        .call(WorkspaceAdd { path: workspace })
        .await
        .unwrap();
    let key = devices(&on_second).await.key;

    let source = Source {
        home: first,
        client: on_first,
        dir,
        id,
    };
    let target = Target {
        home: second,
        client: on_second,
        key,
    };

    (source, target)
}

/// A file's text with CRLF read as LF: a copy takes its node's line endings, as a clone
/// there would (CRLF under Git for Windows' default `core.autocrlf`).
fn read(dir: &std::path::Path, file: &str) -> String {
    std::fs::read_to_string(dir.join(file))
        .unwrap()
        .replace("\r\n", "\n")
}

/// git's trimmed output, failing the test if git does.
fn git_out(home: &Home, dir: &std::path::Path, args: &[&str]) -> String {
    let out = git(home, dir).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    String::from_utf8_lossy(&out.stdout).trim_end().to_string()
}

/// git run in `dir` as `home`'s user would, with hame's `git-remote-hame` on `PATH`.
fn git(home: &Home, dir: &std::path::Path) -> std::process::Command {
    let hame = home.cmd(&[]);
    let mut git = std::process::Command::new("git");
    for (key, value) in hame.get_envs() {
        match value {
            Some(value) => git.env(key, value),
            None => git.env_remove(key),
        };
    }
    let helpers = home.paths().git_helper().parent().unwrap().to_path_buf();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::join_paths(std::iter::once(helpers).chain(std::env::split_paths(&path)));
    git.current_dir(dir).env("PATH", path.unwrap()).args([
        "-c",
        "user.name=test",
        "-c",
        "user.email=test@example.com",
    ]);

    git
}

#[tokio::test]
async fn a_removed_device_is_cut_off_including_a_connection_it_has_open() {
    let (inviter, joiner) = (Home::new(), Home::new());
    let (inviting, joining) = (inviter.client().await, joiner.client().await);
    let admin = SoftwareKey::generate();
    start_network(&inviting, &admin).await;
    pair(&inviting, &joining, &admin).await;
    let on_inviter = devices(&inviting).await;
    let through = ConnectOptions::new(joiner.paths(), "test").node(&on_inviter.key);
    let open = Client::connect(through.clone()).await.unwrap();
    open.call(DaemonStatus {}).await.unwrap();

    let joiner_key = devices(&joining).await.key;
    let revoke = Operation {
        parents: from_text(&on_inviter.heads, "heads").unwrap(),
        change: Change::Revoke(joiner_key.parse().unwrap()),
        signer: admin.key(),
    }
    .sign(&admin)
    .unwrap();
    inviting
        .call(DeviceRevoke {
            operation: to_text(&revoke),
        })
        .await
        .unwrap();
    let after = tokio::time::timeout(Duration::from_secs(10), open.call(DaemonStatus {})).await;
    let again = Client::connect(through).await;

    assert!(
        matches!(after, Ok(Err(_))),
        "the open connection still works: {after:?}"
    );
    assert!(again.is_err(), "a removed device connected again");
    assert_eq!(devices(&inviting).await.devices.len(), 1);
}

/// Pairs `joining`'s daemon into the network `inviting`'s daemon is in, approved with
/// `admin`: the link, and the codes both sides showed.
async fn pair(
    inviting: &Client,
    joining: &Client,
    admin: &SoftwareKey,
) -> (String, (String, String)) {
    let mut invitation = inviting.stream(PairInvite {}).await.unwrap();
    let Invitation::Link { link } = next(&mut invitation).await else {
        panic!("the invitation starts with the link");
    };
    let mut join = joining.stream(join_with(&link)).await.unwrap();
    let joiner_code = next(&mut join).await.code;
    let Invitation::Request {
        id,
        code,
        device,
        parents,
    } = next(&mut invitation).await
    else {
        panic!("a request follows the link");
    };
    let device: Device = from_text(&device, "device").unwrap();
    let parents: BTreeSet<OpId> = from_text(&parents, "parents").unwrap();
    let add = Operation {
        parents,
        change: Change::Add(device),
        signer: admin.key(),
    }
    .sign(admin)
    .unwrap();
    inviting
        .call(PairApprove {
            id,
            operation: to_text(&add),
        })
        .await
        .unwrap();
    let joined = ended(join.next()).await;
    assert!(joined.is_none(), "the join failed: {joined:?}");

    (link, (code, joiner_code))
}

async fn start_network(client: &Client, admin: &SoftwareKey) {
    let status = devices(client).await;
    let genesis = Operation {
        parents: BTreeSet::new(),
        change: Change::Genesis(Device {
            key: status.key.parse().unwrap(),
            name: "inviter".into(),
            kind: DeviceKind::Node,
            admin: Some(admin.key()),
        }),
        signer: admin.key(),
    }
    .sign(admin)
    .unwrap();

    client
        .call(NetworkCreate {
            genesis: to_text(&genesis),
        })
        .await
        .unwrap();
}

fn join_with(link: &str) -> NetworkJoin {
    NetworkJoin {
        link: link.into(),
        name: "joiner".into(),
        admin: None,
    }
}

async fn devices(client: &Client) -> Devices {
    client.call(DeviceStatus {}).await.unwrap()
}

fn keys(devices: &Devices) -> BTreeSet<String> {
    devices.devices.iter().map(|d| d.key.clone()).collect()
}

fn names(devices: &Devices) -> BTreeSet<String> {
    devices.devices.iter().map(|d| d.name.clone()).collect()
}

/// What a stream's last `next` gives, failing the test if it takes over 10 seconds.
async fn ended<T>(last: impl Future<Output = Option<T>>) -> Option<T> {
    tokio::time::timeout(Duration::from_secs(10), last)
        .await
        .expect("the stream stalled")
}
