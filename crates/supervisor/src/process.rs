//! Running commands: each in its own process group, with stdout and stderr written straight
//! to one file (so output survives even a supervisor crash), and its exit recorded on disk.
//!
//! Each command has a folder `processes/<id>/` holding `meta.json` (what was run, pid,
//! start marker, where its output goes) and, once it has ended, `exit.json`. The output
//! file is wherever the daemon asked.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard};

use hame_platform::fs::PrivatePath;
use hame_platform::process::{ProcessGroup, Signal};
use hame_proto::rpc::message::{ErrorBody, ErrorCode};
use hame_proto::supervisor::{ProcessId, ProcessInfo, ProcessState, Spawn, StopSignal};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tracing::{info, warn};

#[derive(Debug, thiserror::Error)]
pub(crate) enum ProcessError {
    #[error("invalid process id `{0}`")]
    InvalidId(ProcessId),
    #[error("argv is empty")]
    EmptyArgv,
    #[error("process id `{0}` is already in use")]
    IdInUse(ProcessId),
    #[error("no process `{0}`")]
    NotFound(ProcessId),
    #[error("process `{0}` is still running")]
    StillRunning(ProcessId),
    #[error("could not start `{program}`: {source}")]
    Start {
        program: String,
        #[source]
        source: std::io::Error,
    },
    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
}

impl ProcessError {
    fn io(context: impl Into<String>) -> impl FnOnce(std::io::Error) -> Self {
        move |source| ProcessError::Io {
            context: context.into(),
            source,
        }
    }
}

impl From<ProcessError> for ErrorBody {
    fn from(error: ProcessError) -> Self {
        let code = match &error {
            ProcessError::InvalidId(_)
            | ProcessError::EmptyArgv
            | ProcessError::IdInUse(_)
            | ProcessError::StillRunning(_) => ErrorCode::InvalidParams,
            ProcessError::NotFound(_) => ErrorCode::NotFound,
            ProcessError::Start { .. } | ProcessError::Io { .. } => ErrorCode::Internal,
        };

        ErrorBody::new(code, error.to_string())
    }
}

/// What's recorded about a command when it starts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Meta {
    pub id: ProcessId,
    pub pid: u32,
    pub started_at: i64,
    /// The OS's start time for `pid`, so a later supervisor only ever stops this exact
    /// process, never an unrelated one that reused the pid.
    pub start_marker: Option<String>,
    pub argv: Vec<String>,
    pub cwd: Option<String>,
    pub output: String,
}

/// Every command this supervisor knows about, running or ended.
#[derive(Debug)]
pub(crate) struct Registry {
    dir: PathBuf,
    state: Mutex<State>,
}

#[derive(Debug)]
struct State {
    processes: HashMap<ProcessId, ProcessInfo>,
    /// One channel per open watch. Unbounded, so a watch that falls behind queues exits
    /// rather than losing them.
    watchers: Vec<mpsc::UnboundedSender<ProcessInfo>>,
}

impl Registry {
    pub(crate) fn new(dir: PathBuf, known: Vec<ProcessInfo>) -> Self {
        Self {
            dir,
            state: Mutex::new(State {
                processes: known.into_iter().map(|p| (p.id.clone(), p)).collect(),
                watchers: Vec::new(),
            }),
        }
    }

    pub(crate) fn list(&self) -> Vec<ProcessInfo> {
        let mut list: Vec<_> = self.lock().processes.values().cloned().collect();
        list.sort_by(|a, b| a.started_at.cmp(&b.started_at).then(a.id.cmp(&b.id)));

        list
    }

    pub(crate) fn running(&self) -> usize {
        self.lock()
            .processes
            .values()
            .filter(|p| !p.ended())
            .count()
    }

    /// The commands that have ended so far, and a channel for each that ends from now on.
    /// Both come from one lock that [`Registry::finish`] also takes, so every exit is in
    /// exactly one of them.
    pub(crate) fn watch(&self) -> (Vec<ProcessInfo>, mpsc::UnboundedReceiver<ProcessInfo>) {
        let (sender, receiver) = mpsc::unbounded_channel();
        let mut state = self.lock();
        let mut ended: Vec<_> = state
            .processes
            .values()
            .filter(|p| p.ended())
            .cloned()
            .collect();
        ended.sort_by(|a, b| a.started_at.cmp(&b.started_at).then(a.id.cmp(&b.id)));
        state.watchers.push(sender);

        (ended, receiver)
    }

    /// Starts a command and returns its record. Its exit is recorded and sent to watchers
    /// when it happens.
    pub(crate) async fn spawn(self: &Arc<Self>, spec: Spawn) -> Result<ProcessInfo, ProcessError> {
        if !spec.has_valid_id() {
            return Err(ProcessError::InvalidId(spec.id));
        }
        let Some((program, args)) = spec.argv.split_first() else {
            return Err(ProcessError::EmptyArgv);
        };
        let dir = self.dir.join(&spec.id);
        if self.lock().processes.contains_key(&spec.id) || dir.exists() {
            return Err(ProcessError::IdInUse(spec.id));
        }

        dir.create_private_dir()
            .map_err(ProcessError::io(format!("creating {}", dir.display())))?;
        let output = open_output(Path::new(&spec.output)).map_err(|source| {
            let _ = std::fs::remove_dir_all(&dir);
            ProcessError::Io {
                context: format!("creating {}", spec.output),
                source,
            }
        })?;
        let stderr = output
            .try_clone()
            .map_err(ProcessError::io("sharing the output file"))?;

        let mut command = tokio::process::Command::new(program);
        command
            .args(args)
            .envs(spec.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(Stdio::from(output))
            .stderr(Stdio::from(stderr))
            .kill_on_drop(false);
        if let Some(cwd) = &spec.cwd {
            command.current_dir(cwd);
        }
        // Its own process group: signals reach everything it starts, and it isn't tied to
        // any terminal or to this supervisor's group. On Windows, no console window either.
        #[cfg(unix)]
        command.process_group(0);
        #[cfg(windows)]
        command.creation_flags(hame_platform::process::CREATE_NO_WINDOW);

        let mut child = command.spawn().map_err(|source| {
            let _ = std::fs::remove_dir_all(&dir);
            ProcessError::Start {
                program: program.clone(),
                source,
            }
        })?;
        let pid = child.id().expect("a child just started has a pid");
        let group = ProcessGroup { pid };
        // A command that couldn't be stopped mustn't run.
        #[cfg(windows)]
        if let Err(source) = {
            let handle = child.raw_handle().expect("a running child has a handle");
            // SAFETY: `child` owns the handle and outlives the borrow.
            #[allow(unsafe_code)]
            group.adopt(unsafe { std::os::windows::io::BorrowedHandle::borrow_raw(handle) })
        } {
            let _ = child.start_kill();
            let _ = std::fs::remove_dir_all(&dir);
            return Err(ProcessError::Start {
                program: program.clone(),
                source,
            });
        }
        let meta = Meta {
            id: spec.id.clone(),
            pid,
            started_at: now_ms(),
            start_marker: tokio::task::spawn_blocking(move || group.start_marker())
                .await
                .expect("looking up a start marker doesn't panic"),
            argv: spec.argv.clone(),
            cwd: spec.cwd.clone(),
            output: spec.output.clone(),
        };
        write_json(&dir.join("meta.json"), &meta)?;

        let info = ProcessInfo {
            id: spec.id.clone(),
            pid,
            started_at: meta.started_at,
            state: ProcessState::Running,
            output: spec.output,
        };
        self.lock().processes.insert(spec.id.clone(), info.clone());
        info!(id = %spec.id, pid, "started command");

        let registry = Arc::clone(self);
        tokio::spawn(async move {
            let state = match child.wait().await {
                Ok(status) => exited(status),
                Err(e) => {
                    warn!(error = %e, "waiting for a command failed");
                    ProcessState::Lost { ended_at: now_ms() }
                }
            };
            registry.finish(&spec.id, state);
        });

        Ok(info)
    }

    /// Records a command's end on disk and in the registry, and sends it to every watcher.
    fn finish(&self, id: &str, state: ProcessState) {
        if let Err(e) = write_json(&self.dir.join(id).join("exit.json"), &state) {
            warn!(id, error = %e, "could not record a command's exit");
        }

        let mut guard = self.lock();
        let State {
            processes,
            watchers,
        } = &mut *guard;
        let Some(info) = processes.get_mut(id) else {
            return;
        };
        info.state = state;
        watchers.retain(|watcher| watcher.send(info.clone()).is_ok());
        info!(id, state = ?info.state, "command ended");
    }

    /// Sends a signal to a running command's whole process group.
    pub(crate) fn signal(&self, id: &str, signal: StopSignal) -> Result<(), ProcessError> {
        let info = self
            .lock()
            .processes
            .get(id)
            .cloned()
            .ok_or_else(|| ProcessError::NotFound(id.to_string()))?;
        if info.ended() {
            return Ok(());
        }
        let signal = match signal {
            StopSignal::Interrupt => Signal::Interrupt,
            StopSignal::Terminate => Signal::Terminate,
            StopSignal::Kill => Signal::Kill,
        };

        ProcessGroup { pid: info.pid }
            .signal(signal)
            .map_err(ProcessError::io(format!("signalling `{id}`")))
    }

    /// Deletes an ended command's folder and record.
    pub(crate) fn forget(&self, id: &str) -> Result<(), ProcessError> {
        let mut state = self.lock();
        match state.processes.get(id) {
            None => return Err(ProcessError::NotFound(id.to_string())),
            Some(info) if !info.ended() => return Err(ProcessError::StillRunning(id.to_string())),
            Some(_) => {}
        }

        std::fs::remove_dir_all(self.dir.join(id))
            .map_err(ProcessError::io(format!("removing `{id}`")))?;
        state.processes.remove(id);

        Ok(())
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("registry poisoned")
    }
}

fn exited(status: std::process::ExitStatus) -> ProcessState {
    #[cfg(unix)]
    let signal = std::os::unix::process::ExitStatusExt::signal(&status);
    #[cfg(not(unix))]
    let signal = None;

    ProcessState::Exited {
        code: status.code(),
        signal,
        ended_at: now_ms(),
    }
}

/// A command's output file, private to the user. Stdout and stderr share the handle, so
/// they share its position and keep their order.
fn open_output(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.append(true).mode(0o600);
    }
    // Git Bash's programs can't write through an append-only handle (their writes fail
    // and the output is lost), so Windows gets a plain write handle. The file is new for
    // each command, so writing starts at its end anyway.
    #[cfg(windows)]
    options.write(true);

    options.open(path)
}

pub(crate) fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), ProcessError> {
    let bytes = serde_json::to_vec_pretty(value).expect("process records serialize");

    path.write_private_atomic(&bytes)
        .map_err(ProcessError::io(format!("writing {}", path.display())))
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}
