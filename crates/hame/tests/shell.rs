//! A person's `!` commands end to end: a real daemon and supervisor.

mod common;

use std::time::Duration;

use common::{Home, session};
use hame_client::{Client, ConnectOptions};
use hame_proto::control::session::{
    SessionEvent, SessionId, SessionInterrupt, SessionSubscribe, ShellEnd, ShellRun,
    SubscriptionItem,
};

/// The `shell.ended` event for command `id`.
async fn ended(client: &Client, session: SessionId, id: &str) -> (String, ShellEnd) {
    let mut sub = client
        .stream(SessionSubscribe {
            session,
            after_seq: 0,
        })
        .await
        .unwrap();
    loop {
        let item = tokio::time::timeout(Duration::from_secs(20), sub.next())
            .await
            .expect("the command never ended")
            .expect("stream ended")
            .expect("stream failed");
        if let SubscriptionItem::Event { record } = item
            && let SessionEvent::ShellEnded {
                id: ended,
                output,
                end,
                ..
            } = record.event
            && ended == id
        {
            return (output, end);
        }
    }
}

async fn run(client: &Client, session: SessionId, command: &str) -> String {
    client
        .call(ShellRun {
            session,
            command: command.into(),
        })
        .await
        .unwrap()
        .id
}

#[tokio::test]
async fn a_shell_command_running_through_a_restart_is_recorded_with_its_real_end() {
    let home = Home::new();
    home.use_git_bash();
    home.status();
    let (client, session) = session(&home).await;
    let marker = home.folder("project").join("started");

    let id = run(&client, session, "touch started; sleep 2; echo after").await;
    common::wait_until(Duration::from_secs(20), || marker.exists());
    let restarted = home.cmd(&["daemon", "restart"]).output().unwrap();
    assert!(restarted.status.success());
    let client = Client::connect(ConnectOptions::new(home.paths(), "test"))
        .await
        .unwrap();
    let (output, end) = ended(&client, session, &id).await;

    assert_eq!(output, "after\n");
    assert_eq!(
        end,
        ShellEnd::Exited {
            code: Some(0),
            signal: None
        }
    );
}

#[tokio::test]
async fn an_interrupt_stops_a_running_shell_command() {
    let home = Home::new();
    home.use_git_bash();
    home.status();
    let (client, session) = session(&home).await;
    let (marker, survived) = (
        home.folder("project").join("started"),
        home.folder("project").join("survived"),
    );

    let id = run(&client, session, "touch started; sleep 2; touch survived").await;
    common::wait_until(Duration::from_secs(20), || marker.exists());
    client.call(SessionInterrupt { session }).await.unwrap();
    let (_, end) = ended(&client, session, &id).await;
    tokio::time::sleep(Duration::from_secs(4)).await;

    assert_eq!(end, ShellEnd::Interrupted);
    assert!(!survived.exists(), "the command kept running");
}
