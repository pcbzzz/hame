//! What a starting supervisor does with the folders a previous one left behind.
//!
//! - Ended commands (with `exit.json`) are loaded so the daemon can still read them.
//! - Commands that were running when the previous supervisor died are still running,
//!   unwatched: a parent's death doesn't kill its children on Unix. If one can be positively
//!   identified (same pid *and* same OS start time), its whole process group is stopped.
//!   Either way it's marked lost.
//! - Ended commands older than the retention period are deleted.

use std::path::{Path, PathBuf};
use std::time::Duration;

use hame_platform::process::{ProcessGroup, Signal};
use hame_proto::supervisor::{ProcessInfo, ProcessState};
use tracing::{info, warn};

use crate::process::{Meta, Registry, now_ms, write_json};

/// How long ended commands are kept if the daemon never forgets them.
const RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// How long a leftover command gets to stop after the polite signal.
const STOP_GRACE: Duration = Duration::from_secs(2);

impl Registry {
    /// The registry for `dir`, with whatever a previous supervisor left there recovered.
    pub(crate) async fn open(dir: PathBuf) -> Self {
        let mut known = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }
                match recover(&path).await {
                    Some(info) => known.push(info),
                    None => {
                        let _ = std::fs::remove_dir_all(&path);
                    }
                }
            }
        }

        Self::new(dir, known)
    }
}

/// The command's record, or `None` if its folder should be deleted.
async fn recover(path: &Path) -> Option<ProcessInfo> {
    // No metadata means it never finished starting; nothing to keep.
    let meta: Meta = read_json(&path.join("meta.json"))?;
    let state = match read_json::<ProcessState>(&path.join("exit.json")) {
        Some(state) => {
            let expired = state
                .ended_at()
                .is_some_and(|t| now_ms() - t > RETENTION.as_millis() as i64);
            if expired {
                return None;
            }
            state
        }
        None => meta.stop_if_left_running(path).await,
    };

    Some(ProcessInfo {
        id: meta.id,
        pid: meta.pid,
        started_at: meta.started_at,
        state,
        output: path.join("output").display().to_string(),
    })
}

impl Meta {
    /// Stops the command if it's still running and positively this process, and records
    /// it as lost either way.
    async fn stop_if_left_running(&self, path: &Path) -> ProcessState {
        let group = ProcessGroup { pid: self.pid };
        let same_process = match &self.start_marker {
            Some(marker) if group.is_alive() => {
                tokio::task::spawn_blocking(move || group.start_marker())
                    .await
                    .expect("looking up a start marker doesn't panic")
                    .as_ref()
                    == Some(marker)
            }
            _ => false,
        };

        if same_process {
            info!(id = %self.id, pid = self.pid, "stopping a command left running by a previous supervisor");
            let _ = group.signal(Signal::Terminate);
            let deadline = tokio::time::Instant::now() + STOP_GRACE;
            while group.is_alive() && tokio::time::Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            if group.is_alive() {
                let _ = group.signal(Signal::Kill);
            }
        } else if group.is_alive() {
            warn!(id = %self.id, pid = self.pid, "pid now belongs to a different process; leaving it alone");
        }

        let state = ProcessState::Lost { ended_at: now_ms() };
        if let Err(e) = write_json(&path.join("exit.json"), &state) {
            warn!(error = %e, "could not record a lost command");
        }

        state
    }
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}
