//! End-to-end tests for config, trust and workspaces through a real daemon.

mod common;

use std::path::Path;
use std::time::Duration;

use common::Home;
use harness_client::{Client, ClientError, ConnectOptions, Subscription};
use harness_proto::control::config::{
    ConfigResolve, ConfigSubscribe, ProjectAdd, ProjectList, ProjectRemove, WorkspaceAdd,
    WorkspaceList, WorkspaceRemove,
};
use harness_proto::control::config::{Level, PermissionMode, ProblemKind, Resolution};
use harness_proto::control::session::SessionCreate;
use harness_proto::rpc::message::ErrorCode;

async fn client(home: &Home) -> Client {
    home.status(); // starts the daemon
    Client::connect(ConnectOptions::new(home.paths(), "test"))
        .await
        .unwrap()
}

fn s(path: &Path) -> String {
    path.display().to_string()
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

async fn next(sub: &mut Subscription<Resolution>) -> Resolution {
    tokio::time::timeout(Duration::from_secs(10), sub.next())
        .await
        .expect("no config update arrived")
        .expect("stream ended")
        .expect("stream failed")
}

#[tokio::test]
async fn sessions_run_only_in_projects_you_have_added() {
    let home = Home::new();
    let client = client(&home).await;
    let app = home.folder("app");
    let src = home.folder("app/src");

    match client
        .call(SessionCreate {
            title: None,
            working_dir: s(&src),
        })
        .await
    {
        Err(ClientError::Daemon(e)) => {
            assert_eq!(e.code, ErrorCode::NotTrusted);
            assert!(e.message.contains(&s(&src)), "{}", e.message);
        }
        other => panic!("expected not trusted, got {other:?}"),
    }

    let added = client.call(ProjectAdd { path: s(&app) }).await.unwrap();
    assert_eq!(added.path, s(&app));
    assert_eq!(
        client.call(ProjectList {}).await.unwrap().projects,
        vec![added]
    );
    // Anywhere inside the project works; the session keeps the canonical folder.
    let session = client
        .call(SessionCreate {
            title: None,
            working_dir: s(&src),
        })
        .await
        .unwrap();
    assert_eq!(session.working_dir, s(&src));

    client.call(ProjectRemove { path: s(&app) }).await.unwrap();
    assert!(
        client
            .call(ProjectList {})
            .await
            .unwrap()
            .projects
            .is_empty()
    );
    assert!(matches!(
        client.call(SessionCreate { title: None, working_dir: s(&app) }).await,
        Err(ClientError::Daemon(e)) if e.code == ErrorCode::NotTrusted
    ));
}

#[tokio::test]
async fn workspaces_name_the_project_to_trust_and_keep_your_comments() {
    let home = Home::new();
    let client = client(&home).await;
    let global = home.paths().config.join("config.toml");
    write(&global, "# mine\n[model]\ndefault = \"m\" # pinned\n");
    let projects = home.folder("Projects");
    let deep = home.folder("Projects/new-app/src/bin");

    let listed = client
        .call(WorkspaceAdd { path: s(&projects) })
        .await
        .unwrap()
        .workspaces;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].path, s(&projects));
    let text = std::fs::read_to_string(&global).unwrap();
    assert!(text.starts_with("# mine\n"), "{text}");
    assert!(text.contains("default = \"m\" # pinned"), "{text}");

    // Inside a workspace, the folder to trust is the workspace's direct child.
    let resolution = client.call(ConfigResolve { path: s(&deep) }).await.unwrap();
    assert_eq!(resolution.workspace, Some(s(&projects)));
    assert_eq!(resolution.project, None);
    assert_eq!(resolution.untrusted, Some(s(&projects.join("new-app"))));
    let error = client
        .call(SessionCreate {
            title: None,
            working_dir: s(&deep),
        })
        .await
        .unwrap_err();
    assert!(error.to_string().contains("new-app"), "{error}");

    client
        .call(ProjectAdd {
            path: (s(&projects.join("new-app"))),
        })
        .await
        .unwrap();
    let resolution = client.call(ConfigResolve { path: s(&deep) }).await.unwrap();
    assert_eq!(resolution.project, Some(s(&projects.join("new-app"))));
    assert_eq!(resolution.untrusted, None);

    assert!(
        client
            .call(WorkspaceRemove { path: s(&projects) })
            .await
            .unwrap()
            .workspaces
            .is_empty()
    );
    assert!(
        client
            .call(WorkspaceList {})
            .await
            .unwrap()
            .workspaces
            .is_empty()
    );
    let text = std::fs::read_to_string(&global).unwrap();
    assert!(!text.contains("workspace"), "{text}");
    assert!(text.contains("default = \"m\" # pinned"), "{text}");
}

#[tokio::test]
async fn nothing_in_an_untrusted_folder_is_read() {
    let home = Home::new();
    let client = client(&home).await;
    let repo = home.folder("cloned");
    write(
        &repo.join(".harness/config.toml"),
        "[model]\ndefault = \"from-the-repo\"\n",
    );

    let resolution = client.call(ConfigResolve { path: s(&repo) }).await.unwrap();
    assert_eq!(resolution.untrusted, Some(s(&repo)));
    assert_eq!(resolution.settings.model.source.level, Level::Builtin);
    assert!(resolution.problems.is_empty(), "{:?}", resolution.problems);

    client.call(ProjectAdd { path: s(&repo) }).await.unwrap();
    let resolution = client.call(ConfigResolve { path: s(&repo) }).await.unwrap();
    assert_eq!(resolution.settings.model.value, "from-the-repo");
    assert_eq!(resolution.settings.model.source.level, Level::Project);
}

#[tokio::test]
async fn repo_files_can_restrict_but_not_grant() {
    let home = Home::new();
    let client = client(&home).await;
    let app = home.folder("app");
    client.call(ProjectAdd { path: s(&app) }).await.unwrap();
    write(
        &home.paths().config.join("config.toml"),
        "[permissions]\nmode = \"accept_edits\"\nallow = [\"Bash(git status)\"]\n",
    );
    let project_file = app.join(".harness/config.toml");
    write(
        &project_file,
        "[permissions]\nmode = \"allow_all\"\nallow = [\"Bash(rm -rf *)\"]\ndeny = [\"Bash(curl *)\"]\n",
    );

    let resolution = client.call(ConfigResolve { path: s(&app) }).await.unwrap();
    let settings = &resolution.settings;
    assert_eq!(settings.mode.value, PermissionMode::AcceptEdits);
    assert_eq!(settings.mode.source.level, Level::Global);
    let allow: Vec<_> = settings.allow.iter().map(|r| r.value.as_str()).collect();
    assert_eq!(allow, ["Bash(git status)"]);
    let deny: Vec<_> = settings.deny.iter().map(|r| r.value.as_str()).collect();
    assert_eq!(deny, ["Bash(curl *)"]);
    assert_eq!(settings.deny[0].source.level, Level::Project);

    let warnings: Vec<_> = resolution
        .problems
        .iter()
        .filter(|p| p.kind == ProblemKind::Warning && p.file == s(&project_file))
        .collect();
    assert_eq!(warnings.len(), 2, "{:?}", resolution.problems);
}

#[tokio::test]
async fn config_updates_arrive_live() {
    let home = Home::new();
    let client = client(&home).await;
    let app = home.folder("app");
    client.call(ProjectAdd { path: s(&app) }).await.unwrap();

    let mut sub = client
        .stream(ConfigSubscribe { path: s(&app) })
        .await
        .unwrap();
    let initial = next(&mut sub).await;
    assert_eq!(initial.settings.model.source.level, Level::Builtin);

    // A project config file appearing (its .harness folder too) is noticed.
    write(
        &app.join(".harness/config.toml"),
        "[model]\ndefault = \"live\"\n",
    );
    let updated = next(&mut sub).await;
    assert_eq!(updated.settings.model.value, "live");

    // A broken edit keeps the last good settings and reports why.
    write(&app.join(".harness/config.toml"), "[model\n");
    let broken = next(&mut sub).await;
    assert_eq!(broken.settings.model.value, "live");
    assert!(
        broken.problems.iter().any(|p| p.kind == ProblemKind::Error),
        "{:?}",
        broken.problems
    );

    // Fixing it clears the problem.
    write(
        &app.join(".harness/config.toml"),
        "[model]\nreasoning = \"high\"\n",
    );
    let fixed = next(&mut sub).await;
    assert!(fixed.problems.is_empty(), "{:?}", fixed.problems);
    // Your global config is watched too.
    write(
        &home.paths().config.join("config.toml"),
        "[model]\ndefault = \"global\"\n",
    );
    let global = next(&mut sub).await;
    assert_eq!(global.settings.model.value, "global");
    assert_eq!(global.settings.model.source.level, Level::Global);
}
