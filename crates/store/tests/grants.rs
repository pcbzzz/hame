//! "Don't ask again" grants, and the waiting-for-approval state.

use hame_proto::control::session::{Answer, GrantScope, SessionEvent, SessionState};
use hame_store::{Grant, Store, View};
use uuid::Uuid;

#[tokio::test]
async fn grants_apply_by_session_project_and_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("hame.db")).unwrap();
    let a = store
        .write(move |w| w.sessions().create(None, "/work".into()))
        .await
        .unwrap()
        .session
        .id;
    let b = store
        .write(move |w| w.sessions().create(None, "/work".into()))
        .await
        .unwrap()
        .session
        .id;
    let grant = |scope, key: &str, rule: &str| Grant {
        scope,
        key: key.into(),
        rule: rule.into(),
    };
    store
        .write(move |w| {
            w.grants().add(&[
                grant(GrantScope::Session, &a.to_string(), "Bash(make *)"),
                grant(GrantScope::Project, "/w/app", "Bash(cargo test *)"),
                grant(GrantScope::Workspace, "/w", "Edit(/docs/**)"),
                grant(GrantScope::Project, "/w/other", "Bash(rm *)"),
            ])
        })
        .await
        .unwrap();
    // Adding one again changes nothing.
    store
        .write(move |w| {
            w.grants()
                .add(&[grant(GrantScope::Project, "/w/app", "Bash(cargo test *)")])
        })
        .await
        .unwrap();

    let folders = vec!["/w/app".to_string(), "/w".to_string()];
    let rules = |grants: Vec<Grant>| grants.into_iter().map(|g| g.rule).collect::<Vec<_>>();
    assert_eq!(
        rules(
            store
                .read({
                    let folders = folders.clone();
                    move |r| r.grants().applying(a, &folders)
                })
                .await
                .unwrap()
        ),
        ["Bash(make *)", "Bash(cargo test *)", "Edit(/docs/**)"]
    );
    assert_eq!(
        rules(
            store
                .read(move |r| r.grants().applying(b, &folders))
                .await
                .unwrap()
        ),
        ["Bash(cargo test *)", "Edit(/docs/**)"]
    );
}

#[tokio::test]
async fn prompts_set_the_waiting_state() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("hame.db")).unwrap();
    let s = store
        .write(move |w| w.sessions().create(None, "/work".into()))
        .await
        .unwrap()
        .session
        .id;
    let state = || async {
        store
            .read(move |r| r.sessions().get(s))
            .await
            .unwrap()
            .unwrap()
            .state
    };
    store
        .write(move |w| {
            w.sessions().append(
                s,
                SessionEvent::TurnStarted {
                    model: "m".into(),
                    reasoning: None,
                },
            )
        })
        .await
        .unwrap();
    let id = Uuid::now_v7();
    store
        .write(move |w| {
            w.sessions().append(
                s,
                SessionEvent::PermissionRequested {
                    id,
                    tool_use_id: "t".into(),
                    tool: "Bash".into(),
                    detail: "make".into(),
                    reason: "run `make`".into(),
                    suggestions: vec![],
                },
            )
        })
        .await
        .unwrap();
    assert_eq!(state().await, SessionState::WaitingForApproval);
    store
        .write(move |w| {
            w.sessions().append(
                s,
                SessionEvent::PermissionAnswered {
                    id,
                    answer: Answer::Deny { message: None },
                },
            )
        })
        .await
        .unwrap();
    assert_eq!(state().await, SessionState::Running);
}
