//! What a starting supervisor does with the folders a previous one left behind.
//!
//! - Finished commands (with `exit.json`) are loaded so the daemon can still read them.
//! - Commands that were running when the previous supervisor died are still running,
//!   unwatched: a parent's death doesn't kill its children on Unix. If one can be positively
//!   identified (same pid *and* same OS start time), its whole process group is stopped.
//!   Either way it's marked lost.
//! - Finished commands older than the retention period are deleted.

use std::path::Path;
use std::time::Duration;

use harness_proto::supervisor::{ProcessInfo, ProcessState, StopSignal};
use tracing::{info, warn};

use crate::process::{Meta, alive, now_ms, signal_group, start_marker, write_json};

/// How long finished commands are kept if the daemon never forgets them.
pub(crate) const RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// How long a leftover command gets to stop after the polite signal.
const STOP_GRACE: Duration = Duration::from_secs(2);

pub(crate) async fn recover(dir: &Path) -> Vec<ProcessInfo> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut known = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        match recover_one(&path).await {
            Some(info) => known.push(info),
            None => {
                let _ = std::fs::remove_dir_all(&path);
            }
        }
    }
    known
}

/// Returns the command's record, or `None` if its folder should be deleted.
async fn recover_one(path: &Path) -> Option<ProcessInfo> {
    // No metadata means it never finished starting; nothing to keep.
    let meta: Meta = read_json(&path.join("meta.json"))?;
    let output = path.join("output").display().to_string();
    let state = match read_json::<ProcessState>(&path.join("exit.json")) {
        Some(state) => {
            if ended_at(&state).is_some_and(|t| now_ms() - t > RETENTION.as_millis() as i64) {
                return None;
            }
            state
        }
        None => stop_leftover(&meta, path).await,
    };
    Some(ProcessInfo {
        id: meta.id,
        pid: meta.pid,
        started_at: meta.started_at,
        state,
        output,
    })
}

async fn stop_leftover(meta: &Meta, path: &Path) -> ProcessState {
    let same_process = match &meta.start_marker {
        Some(marker) if alive(meta.pid) => start_marker(meta.pid).await.as_deref() == Some(marker),
        _ => false,
    };
    if same_process {
        info!(id = %meta.id, pid = meta.pid, "stopping a command left running by a previous supervisor");
        let _ = signal_group(meta.pid, StopSignal::Terminate);
        let deadline = tokio::time::Instant::now() + STOP_GRACE;
        while alive(meta.pid) && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if alive(meta.pid) {
            let _ = signal_group(meta.pid, StopSignal::Kill);
        }
    } else if alive(meta.pid) {
        warn!(id = %meta.id, pid = meta.pid, "pid now belongs to a different process; leaving it alone");
    }
    let state = ProcessState::Lost { ended_at: now_ms() };
    if let Err(e) = write_json(&path.join("exit.json"), &state) {
        warn!(error = %e, "could not record a lost command");
    }
    state
}

fn ended_at(state: &ProcessState) -> Option<i64> {
    match state {
        ProcessState::Exited { ended_at, .. } | ProcessState::Lost { ended_at } => Some(*ended_at),
        ProcessState::Running => None,
    }
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}
