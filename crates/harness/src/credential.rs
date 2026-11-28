//! `harness credential ...`: add, list, remove and choose default provider credentials.
//!
//! Keys are never taken as command-line arguments (they'd end up in shell history): they're
//! typed at a hidden prompt, or piped in on stdin.

use std::io::{BufRead, IsTerminal};
use std::process::ExitCode;

use anyhow::{Context, bail};
use clap::Subcommand;
use harness_client::Client;
use harness_proto::control::credential::{
    CredentialAdd, CredentialInfo, CredentialList, CredentialRemove, CredentialSetDefault, Secret,
};
use zeroize::Zeroizing;

#[derive(Debug, Subcommand)]
pub enum CredentialAction {
    /// Add a credential. Prompts for the key, or reads it from stdin when piped.
    Add {
        /// The provider, e.g. `anthropic`.
        provider: String,
        #[arg(long)]
        label: Option<String>,
        /// Read the key from stdin even if it's a terminal.
        #[arg(long)]
        stdin: bool,
        /// Store the key without checking it with the provider.
        #[arg(long)]
        no_verify: bool,
    },
    /// List credentials (never their secrets).
    List {
        /// Print the credentials as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Remove a credential and its secret.
    Remove { id: String },
    /// Make a credential the default for its provider.
    Default { id: String },
}

pub async fn run(client: &Client, action: CredentialAction) -> anyhow::Result<ExitCode> {
    match action {
        CredentialAction::Add {
            provider,
            label,
            stdin,
            no_verify,
        } => {
            let secret = read_secret(&provider, stdin)?;
            let info = client
                .call(CredentialAdd {
                    provider,
                    label,
                    secret,
                    verify: !no_verify,
                })
                .await?;
            let default = if info.is_default { " (default)" } else { "" };
            println!("added {}{default}", info.id);
        }
        CredentialAction::List { json } => {
            let credentials = client.call(CredentialList {}).await?.credentials;
            if json {
                println!("{}", serde_json::to_string(&credentials)?);
            } else {
                print_table(&credentials);
            }
        }
        CredentialAction::Remove { id } => {
            let removed = client.call(CredentialRemove { id }).await?;
            println!("removed {}", removed.id);
        }
        CredentialAction::Default { id } => {
            let info = client.call(CredentialSetDefault { id }).await?;
            println!("{} is now the default for {}", info.id, info.provider);
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn read_secret(provider: &str, force_stdin: bool) -> anyhow::Result<Secret> {
    // Wiped once read: only the trimmed copy inside the `Secret` is kept.
    let value = if force_stdin || !std::io::stdin().is_terminal() {
        let mut line = Zeroizing::new(String::new());
        std::io::stdin()
            .lock()
            .read_line(&mut line)
            .context("reading the key from stdin")?;
        line
    } else {
        let key = rpassword::prompt_password(format!("{provider} API key: "))
            .context("reading the key")?;
        Zeroizing::new(key)
    };
    let value = value.trim();
    if value.is_empty() {
        bail!("no key given");
    }
    Ok(Secret::new(value))
}

fn print_table(credentials: &[CredentialInfo]) {
    if credentials.is_empty() {
        println!("no credentials");
        return;
    }
    for c in credentials {
        let label = c.label.as_deref().unwrap_or("-");
        let default = if c.is_default { "  (default)" } else { "" };
        println!("{}  {}  {label}  …{}{default}", c.id, c.provider, c.hint);
    }
}
