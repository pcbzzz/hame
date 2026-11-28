//! Running commands: each in its own process group, with stdout and stderr written straight
//! to one file (so output survives even a supervisor crash), and its exit recorded on disk.
//!
//! Each command has a folder `processes/<id>/` holding `meta.json` (what was run, pid,
//! start marker), `output`, and, once it has ended, `exit.json`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;

use harness_platform::fs::PrivatePath;
use harness_proto::rpc::message::{ErrorBody, ErrorCode};
use harness_proto::supervisor::{ProcessId, ProcessInfo, ProcessState, Spawn, StopSignal};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use tracing::{info, warn};

/// What's recorded about a command when it starts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Meta {
    pub id: ProcessId,
    pub pid: u32,
    pub started_at: i64,
    /// The OS's start time for `pid` (from `ps`), used to make sure a later supervisor only
    /// ever stops this exact process, never an unrelated one that reused the pid.
    pub start_marker: Option<String>,
    pub argv: Vec<String>,
    pub cwd: Option<String>,
}

/// Every command this supervisor knows about, running or finished.
#[derive(Debug)]
pub(crate) struct Registry {
    dir: PathBuf,
    entries: Mutex<HashMap<ProcessId, ProcessInfo>>,
    exits: broadcast::Sender<ProcessInfo>,
}

impl Registry {
    pub(crate) fn new(dir: PathBuf, known: Vec<ProcessInfo>) -> Self {
        let (exits, _) = broadcast::channel(256);
        Self {
            dir,
            entries: Mutex::new(known.into_iter().map(|p| (p.id.clone(), p)).collect()),
            exits,
        }
    }

    pub(crate) fn subscribe(&self) -> broadcast::Receiver<ProcessInfo> {
        self.exits.subscribe()
    }

    pub(crate) fn list(&self) -> Vec<ProcessInfo> {
        let mut list: Vec<_> = self.lock().values().cloned().collect();
        list.sort_by(|a, b| a.started_at.cmp(&b.started_at).then(a.id.cmp(&b.id)));
        list
    }

    pub(crate) fn running(&self) -> usize {
        self.lock()
            .values()
            .filter(|p| p.state == ProcessState::Running)
            .count()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<ProcessId, ProcessInfo>> {
        self.entries.lock().expect("registry poisoned")
    }

    /// Starts a command and returns its record. Its exit is recorded and broadcast later.
    pub(crate) async fn spawn(
        self: &std::sync::Arc<Self>,
        spec: Spawn,
    ) -> Result<ProcessInfo, ErrorBody> {
        if !spec.has_valid_id() {
            return Err(ErrorBody::new(
                ErrorCode::InvalidParams,
                format!("invalid process id `{}`", spec.id),
            ));
        }
        let Some((program, args)) = spec.argv.split_first() else {
            return Err(ErrorBody::new(ErrorCode::InvalidParams, "argv is empty"));
        };
        let dir = self.dir.join(&spec.id);
        if self.lock().contains_key(&spec.id) || dir.exists() {
            return Err(ErrorBody::new(
                ErrorCode::InvalidParams,
                format!("process id `{}` is already in use", spec.id),
            ));
        }
        dir.create_private_dir().map_err(|e| {
            ErrorBody::new(
                ErrorCode::Internal,
                format!("creating {}: {e}", dir.display()),
            )
        })?;
        let output_path = dir.join("output");
        let output = open_private_append(&output_path).map_err(|e| {
            ErrorBody::new(
                ErrorCode::Internal,
                format!("creating the output file: {e}"),
            )
        })?;
        let stderr = output.try_clone().map_err(|e| {
            ErrorBody::new(ErrorCode::Internal, format!("sharing the output file: {e}"))
        })?;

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
        // any terminal or to this supervisor's group.
        #[cfg(unix)]
        command.process_group(0);

        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&dir);
                return Err(ErrorBody::new(
                    ErrorCode::Internal,
                    format!("could not start `{program}`: {e}"),
                ));
            }
        };
        let pid = child.id().unwrap_or(0);
        let meta = Meta {
            id: spec.id.clone(),
            pid,
            started_at: now_ms(),
            start_marker: start_marker(pid).await,
            argv: spec.argv.clone(),
            cwd: spec.cwd.clone(),
        };
        write_json(&dir.join("meta.json"), &meta)
            .map_err(|e| ErrorBody::new(ErrorCode::Internal, e))?;
        let info = ProcessInfo {
            id: spec.id.clone(),
            pid,
            started_at: meta.started_at,
            state: ProcessState::Running,
            output: output_path.display().to_string(),
        };
        self.lock().insert(spec.id.clone(), info.clone());
        info!(id = %spec.id, pid, "started command");

        let registry = std::sync::Arc::clone(self);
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

    /// Records a command's end on disk, updates the registry, and tells every client.
    pub(crate) fn finish(&self, id: &str, state: ProcessState) {
        if let Err(e) = write_json(&self.dir.join(id).join("exit.json"), &state) {
            warn!(id, error = %e, "could not record a command's exit");
        }
        let info = {
            let mut entries = self.lock();
            let Some(entry) = entries.get_mut(id) else {
                return;
            };
            entry.state = state;
            entry.clone()
        };
        info!(id, state = ?info.state, "command ended");
        let _ = self.exits.send(info);
    }

    /// Sends a signal to a running command's whole process group.
    pub(crate) fn signal(&self, id: &str, signal: StopSignal) -> Result<(), ErrorBody> {
        let entry = self
            .lock()
            .get(id)
            .cloned()
            .ok_or_else(|| ErrorBody::new(ErrorCode::NotFound, format!("no process `{id}`")))?;
        if entry.state != ProcessState::Running {
            return Ok(()); // already over
        }
        signal_group(entry.pid, signal)
            .map_err(|e| ErrorBody::new(ErrorCode::Internal, format!("signalling `{id}`: {e}")))
    }

    /// Deletes a finished command's folder and record.
    pub(crate) fn forget(&self, id: &str) -> Result<(), ErrorBody> {
        let mut entries = self.lock();
        match entries.get(id) {
            None => {
                return Err(ErrorBody::new(
                    ErrorCode::NotFound,
                    format!("no process `{id}`"),
                ));
            }
            Some(p) if p.state == ProcessState::Running => {
                return Err(ErrorBody::new(
                    ErrorCode::InvalidParams,
                    format!("process `{id}` is still running"),
                ));
            }
            Some(_) => {}
        }
        std::fs::remove_dir_all(self.dir.join(id))
            .map_err(|e| ErrorBody::new(ErrorCode::Internal, format!("removing `{id}`: {e}")))?;
        entries.remove(id);
        Ok(())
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

/// Signals the process group led by `pid` (each command leads its own group).
#[cfg(unix)]
pub(crate) fn signal_group(pid: u32, signal: StopSignal) -> std::io::Result<()> {
    use rustix::process::{Pid, Signal, kill_process_group};
    let pid = i32::try_from(pid)
        .ok()
        .and_then(Pid::from_raw)
        .ok_or_else(|| std::io::Error::other("invalid pid"))?;
    let signal = match signal {
        StopSignal::Interrupt => Signal::INT,
        StopSignal::Terminate => Signal::TERM,
        StopSignal::Kill => Signal::KILL,
    };
    match kill_process_group(pid, signal) {
        Ok(()) => Ok(()),
        Err(e) if e == rustix::io::Errno::SRCH => Ok(()), // already gone
        Err(e) => Err(e.into()),
    }
}

#[cfg(not(unix))]
pub(crate) fn signal_group(_pid: u32, _signal: StopSignal) -> std::io::Result<()> {
    Err(std::io::Error::other(
        "signalling is not supported on this platform yet",
    ))
}

/// Whether a process with this pid exists.
#[cfg(unix)]
pub(crate) fn alive(pid: u32) -> bool {
    use rustix::process::{Pid, test_kill_process};
    i32::try_from(pid)
        .ok()
        .and_then(Pid::from_raw)
        .is_some_and(|pid| test_kill_process(pid).is_ok())
}

#[cfg(not(unix))]
pub(crate) fn alive(_pid: u32) -> bool {
    false
}

/// The OS's start time for `pid`, as `ps` reports it. Combined with the pid, it identifies
/// one exact process.
pub(crate) async fn start_marker(pid: u32) -> Option<String> {
    let output = tokio::process::Command::new("ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .await
        .ok()?;
    let marker = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!marker.is_empty()).then_some(marker)
}

fn open_private_append(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

pub(crate) fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    path.write_private_atomic(&bytes)
        .map_err(|e| format!("writing {}: {e}", path.display()))
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
