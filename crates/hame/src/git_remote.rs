//! `git-remote-hame`: what git runs for `hame://<node>/<project>` remotes
//! (docs/architecture/projects.md#how-a-sync-works). It offers git's `connect` capability
//! and pipes the service git asks for to the project on that node, through the daemon.

use std::process::ExitCode;

use anyhow::Context;
use hame_client::{Client, ConnectOptions, git_stream};
use hame_proto::control::directory::DirectoryList;
use hame_proto::tunnel::Git;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// Runs the helper; git passes the remote's name and its URL.
pub async fn run(options: ConnectOptions, url: &str) -> anyhow::Result<ExitCode> {
    let (node, project) = url
        .strip_prefix("hame://")
        .and_then(|rest| rest.split_once('/'))
        .filter(|(node, project)| !node.is_empty() && !project.is_empty())
        .with_context(|| format!("{url} isn't a hame://<node>/<project> URL"))?;
    let mut stdin = BufReader::new(tokio::io::stdin());
    let mut stdout = tokio::io::stdout();

    loop {
        let mut line = String::new();
        if stdin.read_line(&mut line).await? == 0 {
            return Ok(ExitCode::SUCCESS);
        }
        match line.trim_end() {
            "capabilities" => stdout.write_all(b"connect\n\n").await?,
            "" => return Ok(ExitCode::SUCCESS),
            command => {
                let service = command
                    .strip_prefix("connect ")
                    .with_context(|| format!("git asked for `{command}`, which isn't offered"))?;
                let git = Git {
                    service: service.to_string(),
                    project: project.to_string(),
                    protocol: std::env::var("GIT_PROTOCOL").ok(),
                };
                let key = node_key(&options, node).await?;
                let stream = git_stream(&options, &key, git).await?;
                stdout.write_all(b"\n").await?;
                stdout.flush().await?;

                // git closes neither side first; the session is over once the node's side ends.
                let (mut from, mut to) = tokio::io::split(stream);
                let up = tokio::spawn(async move {
                    let _ = tokio::io::copy_buf(&mut stdin, &mut to).await;
                    let _ = to.shutdown().await;
                });
                tokio::io::copy(&mut from, &mut stdout).await?;
                stdout.flush().await?;
                up.abort();

                return Ok(ExitCode::SUCCESS);
            }
        }
        stdout.flush().await?;
    }
}

/// The key of `node`: given as a key, or found by name in the session directory.
async fn node_key(options: &ConnectOptions, node: &str) -> anyhow::Result<String> {
    if node.parse::<hame_identity::DeviceKey>().is_ok() {
        return Ok(node.to_string());
    }
    let client = Client::connect(options.clone()).await?;
    let directory = client.call(DirectoryList {}).await?;
    let found: Vec<String> = directory
        .nodes
        .into_iter()
        .filter(|n| !n.this && n.info.name == node)
        .map(|n| n.key)
        .collect();

    match found.as_slice() {
        [key] => Ok(key.clone()),
        [] => anyhow::bail!("none of your other nodes is called {node}"),
        _ => anyhow::bail!("more than one of your nodes is called {node}; use its key"),
    }
}
