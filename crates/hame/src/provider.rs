//! `hame provider ...`: add, list and remove providers.
//!
//! Keys are never taken as command-line arguments (they'd end up in shell history): they're
//! typed at a hidden prompt, or piped in on stdin.

use std::io::{BufRead, IsTerminal};
use std::process::ExitCode;

use anyhow::Context;
use clap::Subcommand;
use hame_client::Client;
use hame_proto::control::provider::{
    ProviderAdd, ProviderInfo, ProviderList, ProviderRemove, ProviderType, Secret,
};
use zeroize::Zeroizing;

#[derive(Debug, Subcommand)]
pub enum ProviderAction {
    /// Add a provider. Prompts for its key, or reads it from stdin when piped; an empty key
    /// means it has none.
    Add {
        /// What it connects to, e.g. `anthropic`.
        #[arg(value_parser = provider_type)]
        provider_type: ProviderType,
        /// The name models refer to it by (`<name>/<model>`). Defaults to the type.
        #[arg(long)]
        name: Option<String>,
        /// An endpoint in place of the type's own.
        #[arg(long)]
        url: Option<String>,
        /// Read the key from stdin even if it's a terminal.
        #[arg(long)]
        stdin: bool,
        /// Store the key without checking it with the provider.
        #[arg(long)]
        no_verify: bool,
    },
    /// List providers (never their secrets).
    List {
        /// Print the providers as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Remove a provider and its secret.
    Remove { name: String },
}

pub async fn run(client: &Client, action: ProviderAction) -> anyhow::Result<ExitCode> {
    match action {
        ProviderAction::Add {
            provider_type,
            name,
            url,
            stdin,
            no_verify,
        } => {
            let secret = read_secret(provider_type, stdin)?;
            let added = client
                .call(ProviderAdd {
                    provider_type,
                    name,
                    url,
                    secret,
                    verify: !no_verify,
                })
                .await?;
            println!("added {}", added.name);
        }
        ProviderAction::List { json } => {
            let providers = client.call(ProviderList {}).await?.providers;
            if json {
                println!("{}", serde_json::to_string(&providers)?);
            } else {
                print_table(&providers);
            }
        }
        ProviderAction::Remove { name } => {
            let removed = client.call(ProviderRemove { name }).await?;
            println!("removed {}", removed.name);
        }
    }

    Ok(ExitCode::SUCCESS)
}

fn provider_type(name: &str) -> Result<ProviderType, String> {
    ProviderType::parse(name).ok_or_else(|| {
        let known: Vec<_> = ProviderType::ALL.iter().map(|t| t.as_str()).collect();
        format!("unknown provider type (known: {})", known.join(", "))
    })
}

/// The key typed or piped in, or `None` if it's empty.
fn read_secret(provider_type: ProviderType, force_stdin: bool) -> anyhow::Result<Option<Secret>> {
    // Wiped once read: only the trimmed copy inside the `Secret` is kept.
    let value = if force_stdin || !std::io::stdin().is_terminal() {
        let mut line = Zeroizing::new(String::new());
        std::io::stdin()
            .lock()
            .read_line(&mut line)
            .context("reading the key from stdin")?;
        line
    } else {
        let key = rpassword::prompt_password(format!(
            "{} API key (empty for none): ",
            provider_type.display_name()
        ))
        .context("reading the key")?;
        Zeroizing::new(key)
    };
    let value = value.trim();

    Ok((!value.is_empty()).then(|| Secret::new(value)))
}

fn print_table(providers: &[ProviderInfo]) {
    if providers.is_empty() {
        println!("no providers");
        return;
    }
    for p in providers {
        let url = p.url.as_deref().unwrap_or("-");
        let hint = p
            .hint
            .as_deref()
            .map_or("-".to_string(), |h| format!("…{h}"));
        println!("{}  {}  {url}  {hint}", p.name, p.provider_type.as_str());
    }
}
