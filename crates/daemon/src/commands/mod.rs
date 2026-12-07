//! Commands sessions run, under the process supervisor (docs/architecture/daemon.md): the
//! connection to it (starting it when none answers), waiting on foreground commands,
//! moving them to the background, stopping them, and telling sessions when a background
//! command ends.
//!
//! A command's id is its tool call's id. The store records each until its end is handled,
//! so a restarted daemon finds a running command again and a background exit reaches its
//! session as a notice even if it happened while no daemon ran.

pub(crate) mod powershell;
pub(crate) mod shell;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hame_platform::fs::PrivatePath;
use hame_platform::paths::Paths;
use hame_proto::control::session::{
    InboxItem, InputKind, InputMode, SessionEvent, SessionId, ShellEnd,
};
use hame_proto::rpc::client::Subscription;
use hame_proto::rpc::message::{ErrorBody, ErrorCode};
use hame_proto::supervisor::{
    Forget, List, ProcessInfo, ProcessState, Signal, Spawn, StopSignal, Watch,
};
use hame_store::{Command, Store, StoreError};
use hame_supervisor::SupervisorClient;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tracing::{info, warn};
use uuid::Uuid;

use shell::Shells;

/// How long a stopped command gets to exit after SIGTERM before it's killed.
const STOP_GRACE: Duration = Duration::from_secs(5);

/// A person's `!` command is stopped after this long, the Bash tool's longest timeout.
const USER_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// The most output a result shows, in characters (Claude Code's Bash limit); the rest stays
/// in the output file.
pub(crate) const OUTPUT_LIMIT: usize = 30_000;

/// Which shell a command runs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunShell {
    Bash,
    PowerShell,
}

/// What a session asks to run.
#[derive(Debug, Clone)]
pub(crate) struct Run {
    pub session: SessionId,
    /// The tool call's id.
    pub id: String,
    pub shell: RunShell,
    pub command: String,
    pub background: bool,
    /// A person's `!` command rather than a tool call's.
    pub by_user: bool,
    pub timeout: Duration,
}

/// How a command's call ends.
#[derive(Debug)]
pub(crate) enum Outcome {
    Exited {
        state: ProcessState,
        output: Output,
        /// Where its output file is.
        file: PathBuf,
        /// Why commands run without a snapshot of the user's shell, said once.
        problem: Option<String>,
    },
    /// Started in the background, or still running at its timeout.
    Background {
        file: PathBuf,
        timed_out: bool,
        problem: Option<String>,
    },
}

/// The start of a command's output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Output {
    pub text: String,
    /// Lines left out after `text`.
    pub lines_left: usize,
}

impl Output {
    /// The start of an output file, as a result shows it.
    pub(crate) fn read(file: &Path) -> Self {
        let Ok(handle) = std::fs::File::open(file) else {
            return Output {
                text: String::new(),
                lines_left: 0,
            };
        };
        let mut reader = BufReader::new(handle);
        let mut bytes = Vec::new();
        // Characters are at most 4 bytes; read enough for the limit, then trim.
        let _ = (&mut reader)
            .take((OUTPUT_LIMIT * 4) as u64)
            .read_to_end(&mut bytes);
        let text = String::from_utf8_lossy(&bytes);
        let (text, cut) = match text.char_indices().nth(OUTPUT_LIMIT) {
            Some((at, _)) => (text[..at].to_string(), Some(&text[at..])),
            None => (text.into_owned(), None),
        };
        let Some(rest) = cut else {
            return Output {
                text,
                lines_left: 0,
            };
        };
        let mut lines_left = rest.matches('\n').count();
        let mut line = Vec::new();
        while reader.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
            lines_left += usize::from(line.ends_with(b"\n"));
            line.clear();
        }

        Output { text, lines_left }
    }
}

/// Runs sessions' commands under the supervisor.
pub(crate) struct CommandService {
    paths: Paths,
    /// The `hame` binary, started as `hame supervisor` when none runs.
    program: PathBuf,
    store: Arc<Store>,
    pub shells: Arc<Shells>,
    supervisor: tokio::sync::Mutex<Option<Arc<SupervisorClient>>>,
    /// Calls waiting on their command's exit.
    waiters: Mutex<HashMap<String, oneshot::Sender<ProcessInfo>>>,
    /// Sessions given a notice, to start a turn if they're idle.
    wake: mpsc::UnboundedSender<SessionId>,

    /// Running `!` commands, by id: their session and what stops them.
    user_runs: Mutex<HashMap<String, (SessionId, oneshot::Sender<()>)>>,
    /// Set when the daemon stops: a `!` command keeps running, for the next daemon.
    shutdown: watch::Receiver<bool>,
}

impl std::fmt::Debug for CommandService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CommandService").finish_non_exhaustive()
    }
}

impl CommandService {
    pub(crate) fn new(
        paths: Paths,
        program: PathBuf,
        store: Arc<Store>,
        shells: Arc<Shells>,
        wake: mpsc::UnboundedSender<SessionId>,
        shutdown: watch::Receiver<bool>,
    ) -> Arc<Self> {
        Arc::new(Self {
            paths,
            program,
            store,
            shells,
            supervisor: tokio::sync::Mutex::new(None),
            waiters: Mutex::new(HashMap::new()),
            wake,
            user_runs: Mutex::new(HashMap::new()),
            shutdown,
        })
    }

    /// Picks up after the last daemon: watches for the ends of commands it left (starting
    /// the supervisor so lost ones are reported), and stops the foreground commands of
    /// turns that ended as interrupted.
    pub(crate) async fn recover(
        self: &Arc<Self>,
        interrupted: &[SessionId],
    ) -> Result<(), StoreError> {
        let interrupted = interrupted.to_vec();
        let (left, stop, by_user) = self
            .store
            .read(move |r| {
                let mut stop = Vec::new();
                for session in interrupted {
                    stop.extend(r.commands().foreground(session)?);
                }
                Ok((r.commands().any()?, stop, r.commands().by_user()?))
            })
            .await?;
        if !left {
            return Ok(());
        }
        if let Err(e) = self.client().await {
            warn!(error = %e, "can't reach the supervisor for commands the last daemon left");
            return Ok(());
        }
        for command in stop {
            info!(id = %command.id, "stopping a command whose turn was interrupted");
            self.stop(&command.id).await;
        }
        // Waits on each again; the command text isn't needed for one already started.
        for command in by_user {
            if let Some(shell) = self.user_shell() {
                self.watch_user(command.session, command.id, shell, String::new());
            }
        }

        Ok(())
    }

    /// Runs a command for a call and waits for it, unless it's for the background. A call
    /// whose command is already known (a restart came between) waits on that one instead:
    /// a command never runs twice.
    pub(crate) async fn run(
        self: &Arc<Self>,
        run: Run,
        pause: watch::Receiver<bool>,
    ) -> Result<Outcome, String> {
        let client = self.client().await?;
        // Only Bash has a snapshot of the user's shell.
        let shell = match run.shell {
            RunShell::Bash => Some(self.shells.session(run.session).await),
            RunShell::PowerShell => None,
        };
        let problem = shell
            .as_ref()
            .and_then(|shell| shell.problem.lock().expect("shell poisoned").take());
        let file = self.output_file(run.session, &run.id);
        let id = run.id.clone();
        let known = self
            .store
            .read(move |r| r.commands().get(&id))
            .await
            .map_err(|e| e.to_string())?;

        // Dropped by an interrupt, which stops the command, or a restart, which leaves it.
        let mut guard = StopOnDrop {
            service: Arc::clone(self),
            id: run.id.clone(),
            pause,
            armed: true,
            starting: None,
        };
        let (mut rx, started_at) = match known {
            Some(_) => {
                let rx = self.wait_for(&run.id);
                let listed = client.call(List {}).await.map_err(|e| e.to_string())?;
                let Some(info) = listed.processes.into_iter().find(|p| p.id == run.id) else {
                    guard.disarm();
                    self.forget(&run.id).await;
                    return Err("the command was lost while the daemon restarted".into());
                };
                if info.ended() {
                    guard.disarm();
                    return Ok(self.finish(&run, info, problem).await);
                }
                (rx, info.started_at)
            }
            None => {
                let rx = (!run.background).then(|| self.wait_for(&run.id));
                // The start runs to its end even if this call is dropped meanwhile, so the
                // guard always finds the command it has to stop.
                let start = tokio::spawn({
                    let (service, run, file) = (Arc::clone(self), run.clone(), file.clone());
                    async move { service.spawn(&client, &run, shell.as_deref(), &file).await }
                });
                let started = guard.starting.insert(start).await;
                guard.starting = None;
                let info = match started {
                    Ok(Ok(info)) => info,
                    Ok(Err(e)) => {
                        guard.disarm();
                        return Err(e);
                    }
                    Err(e) => {
                        guard.disarm();
                        return Err(format!("starting the command failed: {e}"));
                    }
                };
                let Some(rx) = rx else {
                    guard.disarm();
                    return Ok(Outcome::Background {
                        file,
                        timed_out: false,
                        problem,
                    });
                };
                (rx, info.started_at)
            }
        };

        let deadline = started_at + run.timeout.as_millis() as i64;
        let left = Duration::from_millis(deadline.saturating_sub(now_ms()).max(0) as u64);
        let exited = tokio::select! {
            exited = &mut rx => exited
                .map(Some)
                .map_err(|_| "the supervisor went away while the command ran".to_string()),
            () = tokio::time::sleep(left) => self.to_background(&run.id, &mut rx).await,
        };
        guard.disarm();

        match exited? {
            Some(info) => Ok(self.finish(&run, info, problem).await),
            None => Ok(Outcome::Background {
                file,
                timed_out: true,
                problem,
            }),
        }
    }

    /// Starts a person's `!` command in the session's shell, recorded as `shell.started`;
    /// `shell.ended` follows once it ends, is interrupted or reaches its time limit.
    pub(crate) async fn run_for_user(
        self: &Arc<Self>,
        session: SessionId,
        command: String,
    ) -> Result<String, ErrorBody> {
        let shell = self.user_shell().ok_or_else(|| {
            ErrorBody::new(ErrorCode::InvalidParams, "no shell to run commands in")
        })?;
        let id = format!("shell_{}", Uuid::now_v7().simple());
        let event = SessionEvent::ShellStarted {
            id: id.clone(),
            command: command.clone(),
        };
        self.store
            .write(move |w| w.sessions().append(session, event))
            .await?;

        self.watch_user(session, id.clone(), shell, command);

        Ok(id)
    }

    /// Stops a session's running `!` commands.
    pub(crate) fn interrupt_user(&self, session: SessionId) {
        let mut runs = self.user_runs.lock().expect("user runs poisoned");
        let ids: Vec<String> = runs
            .iter()
            .filter(|(_, (s, _))| *s == session)
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            if let Some((_, stop)) = runs.remove(&id) {
                let _ = stop.send(());
            }
        }
    }

    /// The shell `!` commands run in: the login shell, else PowerShell.
    fn user_shell(&self) -> Option<RunShell> {
        match (self.shells.kind(), self.shells.powershell()) {
            (Some(_), _) => Some(RunShell::Bash),
            (None, Some(_)) => Some(RunShell::PowerShell),
            (None, None) => None,
        }
    }

    /// Runs (or, after a restart, waits on) a `!` command and records its end. Dropping
    /// the run on an interrupt stops the command; a stopping daemon leaves it running.
    fn watch_user(
        self: &Arc<Self>,
        session: SessionId,
        id: String,
        shell: RunShell,
        command: String,
    ) {
        let (stop, stopped) = oneshot::channel();
        self.user_runs
            .lock()
            .expect("user runs poisoned")
            .insert(id.clone(), (session, stop));
        let run = Run {
            session,
            id: id.clone(),
            shell,
            command,
            background: false,
            by_user: true,
            timeout: USER_TIMEOUT,
        };
        let service = Arc::clone(self);

        tokio::spawn(async move {
            let file = service.output_file(session, &id);
            let ran = tokio::select! {
                ran = service.run(run, service.shutdown.clone()) => Some(ran),
                _ = stopped => None,
            };
            let (output, end) = match ran {
                Some(Ok(Outcome::Exited { state, output, .. })) => {
                    let end = match state {
                        ProcessState::Exited { code, signal, .. } => {
                            ShellEnd::Exited { code, signal }
                        }
                        ProcessState::Lost { .. } | ProcessState::Running => ShellEnd::Lost,
                    };
                    (output, end)
                }
                Some(Ok(Outcome::Background { .. })) => {
                    service.stop(&id).await;
                    (Output::read(&file), ShellEnd::TimedOut)
                }
                Some(Err(message)) => (Output::read(&file), ShellEnd::Failed { message }),
                None => (Output::read(&file), ShellEnd::Interrupted),
            };
            service
                .user_runs
                .lock()
                .expect("user runs poisoned")
                .remove(&id);

            let event = SessionEvent::ShellEnded {
                id: id.clone(),
                output: output.text,
                lines_left: output.lines_left as u64,
                end,
            };
            if let Err(e) = service
                .store
                .write(move |w| w.sessions().append(session, event))
                .await
            {
                warn!(%id, error = %e, "couldn't record the end of a ! command");
            }
        });
    }

    /// Whether a command with this id is waiting to have its end handled.
    pub(crate) async fn known(&self, id: &str) -> bool {
        let id = id.to_string();
        matches!(
            self.store.read(move |r| r.commands().get(&id)).await,
            Ok(Some(_))
        )
    }

    /// Stops a session's background command. False if it isn't one of the session's.
    pub(crate) async fn stop_task(
        self: &Arc<Self>,
        session: SessionId,
        id: &str,
    ) -> Result<bool, String> {
        let owned = id.to_string();
        let known = self
            .store
            .read(move |r| r.commands().get(&owned))
            .await
            .map_err(|e| e.to_string())?;
        if !known.is_some_and(|c| c.session == session && c.background) {
            return Ok(false);
        }
        self.client().await?;
        self.stop(id).await;

        Ok(true)
    }

    /// Where a session's command writes its output.
    pub(crate) fn output_file(&self, session: SessionId, id: &str) -> PathBuf {
        self.paths
            .session_tasks(&session.to_string())
            .join(format!("{id}.output"))
    }

    /// Records the command, then has the supervisor start it in the session's folder:
    /// in `shell`, the session's Bash, or in PowerShell when there's none.
    async fn spawn(
        &self,
        client: &SupervisorClient,
        run: &Run,
        shell: Option<&shell::SessionShell>,
        file: &Path,
    ) -> Result<ProcessInfo, String> {
        let session = run.session;
        let info = self
            .store
            .read(move |r| r.sessions().get(session))
            .await
            .map_err(|e| e.to_string())?
            .ok_or("the session is gone")?;
        let state_dir = self.paths.session_state(&session.to_string());
        let tasks = file.parent().expect("output files are in the tasks folder");
        for dir in [&state_dir, &tasks.to_path_buf()] {
            dir.create_private_dir()
                .map_err(|e| format!("couldn't create {}: {e}", dir.display()))?;
        }
        // A folder removed since a command left the session there starts over.
        let dir = match Path::new(&info.current_dir).is_dir() {
            true => info.current_dir,
            false => info.working_dir,
        };
        let cwd_file = self.cwd_file(session, &run.id);
        let (argv, env) = match shell {
            Some(shell) => self
                .shells
                .command(shell, Path::new(&dir), &run.command, &cwd_file),
            None => self
                .shells
                .powershell()
                .expect("PowerShell commands run only where it's installed")
                .command(Path::new(&dir), &run.command, &cwd_file),
        };
        let command = Command {
            id: run.id.clone(),
            session,
            background: run.background,
            by_user: run.by_user,
        };
        self.store
            .write(move |w| w.commands().add(&command))
            .await
            .map_err(|e| e.to_string())?;

        let spawn = Spawn {
            id: run.id.clone(),
            argv,
            cwd: Some(dir),
            env,
            output: file.display().to_string(),
        };
        match client.call(spawn).await {
            Ok(info) => Ok(info),
            Err(e) => {
                let id = run.id.clone();
                let _ = self.store.write(move |w| w.commands().remove(&id)).await;
                Err(format!("couldn't start the command: {e}"))
            }
        }
    }

    /// The call's result for an ended command: its output and status, and where the
    /// session's next command starts.
    async fn finish(&self, run: &Run, info: ProcessInfo, problem: Option<String>) -> Outcome {
        let file = self.output_file(run.session, &run.id);
        let cwd_file = self.cwd_file(run.session, &run.id);
        let succeeded = matches!(info.state, ProcessState::Exited { code: Some(0), .. });
        let (output, ended_in) = {
            let (file, cwd_file) = (file.clone(), cwd_file.clone());
            tokio::task::spawn_blocking(move || {
                // Canonical, as the working directory is: Git Bash writes `C:/...`.
                let ended_in = std::fs::read_to_string(&cwd_file)
                    .ok()
                    .and_then(|dir| dunce::canonicalize(dir.trim_end_matches('\n')).ok())
                    .map(|dir| dir.display().to_string());
                let _ = std::fs::remove_file(&cwd_file);
                (Output::read(&file), ended_in)
            })
            .await
            .expect("reading output doesn't panic")
        };

        let session = run.session;
        let moved = self
            .store
            .write(move |w| {
                let info = w
                    .sessions()
                    .get(session)?
                    .ok_or(StoreError::NotFound(session))?;
                // Carried over only from a command that succeeded inside the session's
                // working directory.
                let next = match ended_in {
                    Some(dir) if succeeded && Path::new(&dir).starts_with(&info.working_dir) => dir,
                    _ => info.working_dir,
                };
                if next != info.current_dir {
                    w.sessions()
                        .append(session, SessionEvent::CurrentDirChanged { dir: next })?;
                }
                Ok(())
            })
            .await;
        if let Err(e) = moved {
            warn!(%session, error = %e, "couldn't record where the next command starts");
        }
        self.forget(&run.id).await;

        Outcome::Exited {
            state: info.state,
            output,
            file,
            problem,
        }
    }

    /// Moves a command that reached its timeout to the background. Returns its end if it
    /// ended just now, which is then this call's to report.
    async fn to_background(
        &self,
        id: &str,
        exited: &mut oneshot::Receiver<ProcessInfo>,
    ) -> Result<Option<ProcessInfo>, String> {
        let owned = id.to_string();
        self.store
            .write(move |w| w.commands().set_background(&owned))
            .await
            .map_err(|e| e.to_string())?;
        // An exit sent before the waiter is removed is in `exited`; a later one finds the
        // command in the background and becomes a notice.
        self.waiters.lock().expect("waiters poisoned").remove(id);

        Ok(exited.try_recv().ok())
    }

    /// Registers a call waiting on its command's exit.
    fn wait_for(&self, id: &str) -> oneshot::Receiver<ProcessInfo> {
        let (tx, rx) = oneshot::channel();
        self.waiters
            .lock()
            .expect("waiters poisoned")
            .insert(id.to_string(), tx);

        rx
    }

    /// Stops a command's process group: SIGTERM, then SIGKILL if it's still running after
    /// the grace period. Its end is then nobody's to report.
    async fn stop(self: &Arc<Self>, id: &str) {
        let owned = id.to_string();
        if let Err(e) = self.store.write(move |w| w.commands().remove(&owned)).await {
            warn!(id, error = %e, "couldn't forget a stopped command");
        }
        let Ok(client) = self.client().await else {
            return;
        };
        let exited = self.wait_for(id);
        let signal = |signal| Signal {
            id: id.to_string(),
            signal,
        };
        if client.call(signal(StopSignal::Terminate)).await.is_err() {
            self.waiters.lock().expect("waiters poisoned").remove(id);
            return;
        }
        if tokio::time::timeout(STOP_GRACE, exited).await.is_err() {
            self.waiters.lock().expect("waiters poisoned").remove(id);
            let _ = client.call(signal(StopSignal::Kill)).await;
        }
    }

    /// Handles a command's end, as the supervisor reports it.
    async fn ended(self: &Arc<Self>, info: ProcessInfo) {
        let waiter = self
            .waiters
            .lock()
            .expect("waiters poisoned")
            .remove(&info.id);
        let info = match waiter {
            Some(waiter) => match waiter.send(info) {
                Ok(()) => return,
                Err(info) => info,
            },
            None => info,
        };

        let id = info.id.clone();
        let notice = notice_text(&info);
        let handled = self
            .store
            .write(move |w| {
                let session = match w.commands().get(&id)? {
                    None => return Ok(Ended::Nobodys),
                    Some(Command {
                        background: false, ..
                    }) => return Ok(Ended::Awaited),
                    Some(Command { session, .. }) => session,
                };
                w.commands().remove(&id)?;
                let item = InboxItem {
                    id: Uuid::now_v7(),
                    text: notice,
                    attachments: Vec::new(),
                    mode: InputMode::Steer,
                    kind: InputKind::Notice,
                };
                w.sessions()
                    .append(session, SessionEvent::InputAdded { item })?;
                Ok(Ended::Noticed(session))
            })
            .await;
        match handled {
            Ok(Ended::Awaited) => {}
            Ok(Ended::Noticed(session)) => {
                info!(id = %info.id, %session, "a background command ended");
                let _ = self.wake.send(session);
                self.forget(&info.id).await;
            }
            Ok(Ended::Nobodys) => self.forget(&info.id).await,
            Err(e) => warn!(id = %info.id, error = %e, "couldn't record a command's end"),
        }
    }

    /// Drops the command from the store and the supervisor once its end is handled.
    async fn forget(&self, id: &str) {
        let owned = id.to_string();
        if let Err(e) = self.store.write(move |w| w.commands().remove(&owned)).await {
            warn!(id, error = %e, "couldn't forget a command");
        }
        let client = self.supervisor.lock().await.clone();
        if let Some(client) = client
            && let Err(e) = client.call(Forget { id: id.to_string() }).await
        {
            warn!(id, error = %e, "the supervisor couldn't forget a command");
        }
    }

    /// The supervisor connection, connecting (and starting the supervisor) when there's
    /// none, and watching it for exits.
    async fn client(self: &Arc<Self>) -> Result<Arc<SupervisorClient>, String> {
        let mut supervisor = self.supervisor.lock().await;
        if let Some(client) = &*supervisor {
            return Ok(Arc::clone(client));
        }

        let (client, exits) = self.connect().await?;
        *supervisor = Some(Arc::clone(&client));
        tokio::spawn(Arc::clone(self).watch(exits));

        Ok(client)
    }

    async fn connect(&self) -> Result<(Arc<SupervisorClient>, Subscription<ProcessInfo>), String> {
        let client = SupervisorClient::connect_or_start(&self.paths, &self.program)
            .await
            .map_err(|e| e.to_string())?;
        let exits = client
            .stream(Watch {})
            .await
            .map_err(|e| format!("supervisor: {e}"))?;

        Ok((Arc::new(client), exits))
    }

    /// Handles exits as they come. If the supervisor dies, a new one is started at once:
    /// it stops the commands the dead one left running and reports them lost, so calls
    /// waiting on them get their result and nothing runs unsupervised.
    async fn watch(self: Arc<Self>, mut exits: Subscription<ProcessInfo>) {
        loop {
            while let Some(Ok(info)) = exits.next().await {
                self.ended(info).await;
            }
            warn!("lost the supervisor; starting a new one");
            let mut supervisor = self.supervisor.lock().await;
            *supervisor = None;
            match self.connect().await {
                Ok((client, next)) => {
                    *supervisor = Some(client);
                    exits = next;
                }
                Err(e) => {
                    warn!(error = %e, "couldn't start a new supervisor");
                    // Calls waiting on exits learn there won't be any.
                    self.waiters.lock().expect("waiters poisoned").clear();
                    return;
                }
            }
        }
    }

    fn cwd_file(&self, session: SessionId, id: &str) -> PathBuf {
        self.paths
            .session_state(&session.to_string())
            .join(format!("{id}.cwd"))
    }
}

/// Who an ended command's end belongs to.
enum Ended {
    /// A foreground call: a restarted daemon's call picks it up.
    Awaited,
    /// A background command, told to its session.
    Noticed(SessionId),
    /// Stopped, or already handled.
    Nobodys,
}

/// Stops the command when a call is dropped by an interrupt while it starts or waits; a
/// restart's pause leaves it running for the next daemon.
struct StopOnDrop {
    service: Arc<CommandService>,
    id: String,
    pause: watch::Receiver<bool>,
    armed: bool,
    /// The command's start, while it's under way: a stop waits for it.
    starting: Option<JoinHandle<Result<ProcessInfo, String>>>,
}

impl StopOnDrop {
    /// The call finished waiting: nothing to stop.
    fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.service
            .waiters
            .lock()
            .expect("waiters poisoned")
            .remove(&self.id);
        if !self.armed || *self.pause.borrow() {
            return;
        }
        let (service, id, starting) = (
            Arc::clone(&self.service),
            self.id.clone(),
            self.starting.take(),
        );
        tokio::spawn(async move {
            if let Some(start) = starting
                && !matches!(start.await, Ok(Ok(_)))
            {
                return;
            }
            service.stop(&id).await;
        });
    }
}

/// What the agent is told when a background command ends.
fn notice_text(info: &ProcessInfo) -> String {
    let how = match &info.state {
        ProcessState::Exited {
            code: Some(code), ..
        } => format!("exited with code {code}"),
        ProcessState::Exited {
            signal: Some(signal),
            ..
        } => format!("was ended by signal {signal}"),
        ProcessState::Exited { .. } => "exited".to_string(),
        ProcessState::Lost { .. } => {
            "was lost: the process supervisor stopped while it ran".to_string()
        }
        ProcessState::Running => unreachable!("only ended commands are reported"),
    };

    format!(
        "<command-notice>Background command {} {how}. Its output is in {}.</command-notice>",
        info.id, info.output
    )
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}
