//! `harness session ...`: create, list, rename, archive and watch sessions.

use std::io::Write;
use std::process::ExitCode;

use anyhow::{Context, bail};
use clap::Subcommand;
use harness_client::Client;
use harness_proto::session::{SessionId, SessionInfo, SubscriptionItem};

#[derive(Debug, Subcommand)]
pub enum SessionAction {
    /// Create a session in the current directory and print its id.
    New {
        #[arg(long)]
        title: Option<String>,
    },
    /// List sessions, newest first.
    List {
        /// Include archived sessions.
        #[arg(long)]
        all: bool,
        /// Print the sessions as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Rename a session. Leave out the title to clear it.
    Rename {
        session: String,
        title: Option<String>,
    },
    /// Archive a session.
    Archive { session: String },
    /// Unarchive a session.
    Unarchive { session: String },
    /// Print a session's events as JSON lines: history, then live events until Ctrl-C.
    Watch {
        session: String,
        /// Only show events after this sequence number.
        #[arg(long, default_value_t = 0)]
        after: u64,
    },
}

pub async fn run(client: &Client, action: SessionAction) -> anyhow::Result<ExitCode> {
    match action {
        SessionAction::New { title } => {
            let working_dir = std::env::current_dir()
                .ok()
                .map(|d| d.display().to_string());
            let session = client.create_session(title, working_dir).await?;
            println!("{}", session.id);
        }
        SessionAction::List { all, json } => {
            let sessions = client.list_sessions(all).await?;
            if json {
                println!("{}", serde_json::to_string(&sessions)?);
            } else {
                print_table(&sessions);
            }
        }
        SessionAction::Rename { session, title } => {
            let id = resolve(client, &session).await?;
            client.rename_session(id, title).await?;
        }
        SessionAction::Archive { session } => {
            let id = resolve(client, &session).await?;
            client.archive_session(id).await?;
        }
        SessionAction::Unarchive { session } => {
            let id = resolve(client, &session).await?;
            client.unarchive_session(id).await?;
        }
        SessionAction::Watch { session, after } => {
            let id = resolve(client, &session).await?;
            return watch(client, id, after).await;
        }
    }
    Ok(ExitCode::SUCCESS)
}

async fn watch(client: &Client, id: SessionId, after: u64) -> anyhow::Result<ExitCode> {
    let mut subscription = client.subscribe(id, after).await?;
    let mut stdout = std::io::stdout().lock();
    loop {
        let item = tokio::select! {
            _ = tokio::signal::ctrl_c() => return Ok(ExitCode::SUCCESS),
            item = subscription.next() => item,
        };
        match item {
            Some(Ok(SubscriptionItem::Unknown)) => continue,
            Some(Ok(item)) => {
                serde_json::to_writer(&mut stdout, &item)?;
                writeln!(stdout)?;
                stdout.flush()?;
            }
            Some(Err(e)) => return Err(e).context("watching the session"),
            None => return Ok(ExitCode::SUCCESS),
        }
    }
}

/// The short form shown in lists: the last 8 hex digits. Session ids are UUIDv7, whose
/// leading digits are a timestamp, so the end is what tells sessions apart.
pub fn short_id(id: SessionId) -> String {
    let simple = id.simple().to_string();
    simple[simple.len() - 8..].to_string()
}

/// Accepts a full session id, its short form (or any unique ending), or a unique prefix.
async fn resolve(client: &Client, input: &str) -> anyhow::Result<SessionId> {
    if let Ok(id) = input.parse() {
        return Ok(id);
    }
    let input = input.to_ascii_lowercase();
    let wanted = input.replace('-', "");
    let matches: Vec<SessionId> = client
        .list_sessions(true)
        .await?
        .into_iter()
        .map(|s| s.id)
        .filter(|id| {
            let simple = id.simple().to_string();
            simple.ends_with(&wanted) || simple.starts_with(&wanted)
        })
        .collect();
    match matches.as_slice() {
        [id] => Ok(*id),
        [] => bail!("no session matches `{input}`"),
        _ => bail!(
            "`{input}` matches {} sessions; use more characters",
            matches.len()
        ),
    }
}

fn print_table(sessions: &[SessionInfo]) {
    if sessions.is_empty() {
        println!("no sessions");
        return;
    }
    for s in sessions {
        let title = s.title.as_deref().unwrap_or("(untitled)");
        let archived = if s.archived { "  [archived]" } else { "" };
        println!("{}  {title}{archived}", short_id(s.id));
    }
}
