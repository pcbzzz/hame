//! The `hame` command: no arguments opens the TUI, subcommands are the CLI, and
//! `hame daemon` runs the daemon itself.

mod git_remote;
mod provider;
mod tui;

use std::process::ExitCode;
use std::time::Duration;

use anyhow::Context;
use clap::{Parser, Subcommand};
use hame_client::{AutoStart, Client, ClientError, ConnectOptions};
use hame_daemon::{Daemon, Options, RunError};
use hame_platform::lock::{LockError, SingletonLock};
use hame_platform::paths::Paths;
use hame_proto::control::{DaemonRestart, DaemonShutdown, DaemonStatus};
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(name = "hame", version, about = "An AI agent harness")]
struct Cli {
    /// Open a new session instead of this folder's latest.
    #[arg(long, conflicts_with = "resume")]
    new: bool,
    /// Pick a session to open.
    #[arg(long)]
    resume: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the daemon in the foreground, or manage it.
    Daemon {
        #[command(subcommand)]
        action: Option<DaemonAction>,
    },
    /// Add, list and remove providers (the accounts models are used through).
    Provider {
        #[command(subcommand)]
        action: provider::ProviderAction,
    },
    /// Run the process supervisor (started by the daemon; not meant to be run by hand).
    #[command(hide = true)]
    Supervisor,
    /// Show the daemon's status, starting it if it isn't running.
    Status {
        /// Print the status as JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum DaemonAction {
    /// Stop the running daemon. Turns it was running end as interrupted.
    Stop,
    /// Restart the daemon, continuing running turns where they paused.
    Restart,
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let invoked_as = args.first().and_then(|a| {
        std::path::Path::new(a)
            .file_stem()?
            .to_str()
            .map(String::from)
    });
    if invoked_as.as_deref() == Some("git-remote-hame") {
        return block_on(async {
            let paths = Paths::from_env().context("resolving hame folders")?;
            init_logging("warn");
            let url = args
                .get(2)
                .context("git runs this with a remote's name and URL")?;
            git_remote::run(connect_options(paths, "git")?, url).await
        });
    }

    let cli = Cli::parse();
    if matches!(
        cli.command,
        Some(Command::Daemon { action: None } | Command::Supervisor)
    ) {
        hame_platform::spawn::close_inherited_fds();
    }
    block_on(run(cli))
}

fn block_on(work: impl Future<Output = anyhow::Result<ExitCode>>) -> ExitCode {
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("error: could not start the async runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(work) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    let paths = Paths::from_env().context("resolving hame folders")?;
    // The daemon and supervisor log their work; commands only warnings, out of the way.
    init_logging(match cli.command {
        Some(Command::Daemon { action: None } | Command::Supervisor) => "info",
        _ => "warn",
    });

    match cli.command {
        None => {
            let start = match (cli.new, cli.resume) {
                (true, _) => tui::Start::New,
                (_, true) => tui::Start::Resume,
                _ => tui::Start::Latest,
            };
            tui::run(connect_options(paths, "tui")?, start).await
        }
        Some(Command::Daemon { action: None }) => run_daemon(paths).await,
        Some(Command::Daemon {
            action: Some(DaemonAction::Stop),
        }) => stop_daemon(paths).await,
        Some(Command::Daemon {
            action: Some(DaemonAction::Restart),
        }) => restart_daemon(paths).await,
        Some(Command::Status { json }) => status(paths, json).await,
        Some(Command::Supervisor) => run_supervisor(paths).await,
        Some(Command::Provider { action }) => provider::run(&connect(paths).await?, action).await,
    }
}

/// Connects to the daemon, starting it if needed.
async fn connect(paths: Paths) -> anyhow::Result<Client> {
    Ok(Client::connect(connect_options(paths, "cli")?).await?)
}

/// Connecting as `kind`, starting the daemon if needed.
fn connect_options(paths: Paths, kind: &str) -> anyhow::Result<ConnectOptions> {
    let exe = std::env::current_exe().context("finding the hame executable")?;

    Ok(ConnectOptions::new(paths, kind).auto_start(AutoStart::new(exe)))
}

async fn run_daemon(paths: Paths) -> anyhow::Result<ExitCode> {
    let options = Options::from_env(paths)?;
    let daemon = match Daemon::start(options).await {
        Ok(daemon) => daemon,
        Err(e @ RunError::AlreadyRunning) => {
            eprintln!("{e}");
            return Ok(ExitCode::from(2));
        }
        Err(e) => return Err(e.into()),
    };
    daemon.serve(stop_signal()).await;

    Ok(ExitCode::SUCCESS)
}

async fn run_supervisor(paths: Paths) -> anyhow::Result<ExitCode> {
    let mut options = hame_supervisor::Options::default();
    if let Some(secs) = std::env::var("HAME_SUPERVISOR_IDLE_SECS")
        .ok()
        .and_then(|s| s.parse::<f64>().ok())
    {
        options.idle_timeout = std::time::Duration::from_secs_f64(secs);
    }
    match hame_supervisor::run(paths, options, stop_signal()).await {
        Ok(()) => Ok(ExitCode::SUCCESS),
        Err(e @ hame_supervisor::SupervisorError::AlreadyRunning) => {
            eprintln!("{e}");
            Ok(ExitCode::from(2))
        }
        Err(e) => Err(e.into()),
    }
}

async fn stop_daemon(paths: Paths) -> anyhow::Result<ExitCode> {
    match Client::connect(ConnectOptions::new(paths.clone(), "cli")).await {
        Ok(client) => {
            client
                .call(DaemonShutdown {})
                .await
                .context("asking the daemon to stop")?;
            // It answers before it exits; a client right after mustn't reach it.
            wait_until_gone(&paths).await?;
            println!("daemon stopped");
            Ok(ExitCode::SUCCESS)
        }
        Err(ClientError::NotRunning) => {
            println!("daemon is not running");
            Ok(ExitCode::SUCCESS)
        }
        Err(e) => Err(e.into()),
    }
}

/// How long a stopping daemon gets to exit once it has answered.
const EXIT_TIMEOUT: Duration = Duration::from_secs(10);

async fn restart_daemon(paths: Paths) -> anyhow::Result<ExitCode> {
    match Client::connect(ConnectOptions::new(paths.clone(), "cli")).await {
        Ok(client) => {
            client
                .call(DaemonRestart {})
                .await
                .context("asking the daemon to restart")?;
            wait_until_gone(&paths).await?;
        }
        Err(ClientError::NotRunning) => {}
        Err(e) => return Err(e.into()),
    }
    connect(paths).await?;
    println!("daemon restarted");

    Ok(ExitCode::SUCCESS)
}

/// Waits until nothing listens on the daemon's socket, which it stops doing as it exits.
async fn wait_until_gone(paths: &Paths) -> anyhow::Result<()> {
    // The daemon holds its lock until it exits. Probing the socket instead fills its listen
    // backlog, and the refusal after 128 tries looked like an exit.
    let deadline = tokio::time::Instant::now() + EXIT_TIMEOUT;
    loop {
        match SingletonLock::acquire(&paths.lock()) {
            Ok(_) => return Ok(()),
            Err(LockError::Io { source, .. }) => {
                return Err(source).context("waiting for the daemon to exit");
            }
            Err(LockError::Held) if tokio::time::Instant::now() >= deadline => {
                anyhow::bail!("the daemon didn't exit within {EXIT_TIMEOUT:?}")
            }
            Err(LockError::Held) => tokio::time::sleep(Duration::from_millis(20)).await,
        }
    }
}

async fn status(paths: Paths, json: bool) -> anyhow::Result<ExitCode> {
    let client = connect(paths).await?;
    let status = client.call(DaemonStatus {}).await?;
    if json {
        println!("{}", serde_json::to_string(&status)?);
    } else {
        println!("daemon running");
        println!("  version   {}", status.daemon_version);
        println!("  pid       {}", status.pid);
        println!("  uptime    {}", format_uptime(status.uptime_secs));
        println!("  protocol  {}", status.protocol_version);
    }

    Ok(ExitCode::SUCCESS)
}

/// Completes on SIGINT or SIGTERM: a daemon or supervisor run by hand, or stopped by
/// launchd, systemd or `kill`.
async fn stop_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};

        let mut term = signal(SignalKind::terminate()).expect("SIGTERM can be watched at startup");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

fn format_uptime(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m {}s", secs / 60, secs % 60),
        _ => format!("{}h {}m", secs / 3600, (secs % 3600) / 60),
    }
}

fn init_logging(default: &str) {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default));
    // No color codes when stderr is a file, e.g. the daemon log written by auto-start.
    let ansi = std::io::IsTerminal::is_terminal(&std::io::stderr());
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(ansi)
        .try_init();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uptime_formatting() {
        assert_eq!(format_uptime(5), "5s");
        assert_eq!(format_uptime(125), "2m 5s");
        assert_eq!(format_uptime(7260), "2h 1m");
    }

    #[test]
    fn cli_definition_is_valid() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }
}
