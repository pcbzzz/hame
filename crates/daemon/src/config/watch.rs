//! Watching config folders. Folders are reference-counted, so a folder is watched only while
//! something active needs it (D71), and change events are debounced so one save is one
//! reload.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::mpsc;
use tracing::{debug, warn};

/// How long to wait for more events after the first one before reloading.
pub(crate) const DEBOUNCE: Duration = Duration::from_millis(150);

#[derive(Debug)]
pub(crate) struct Watches {
    watcher: Option<RecommendedWatcher>,
    counts: HashMap<PathBuf, usize>,
}

impl Watches {
    /// Starts a watcher whose events arrive (debounced) as unit messages on `changed`.
    pub(crate) fn new(changed: mpsc::UnboundedSender<()>) -> Self {
        let (events_tx, mut events_rx) = mpsc::unbounded_channel::<notify::Result<notify::Event>>();
        let watcher = match notify::recommended_watcher(events_tx) {
            Ok(watcher) => Some(watcher),
            Err(e) => {
                warn!(error = %e, "can't watch config files; changes apply at the next turn only");
                None
            }
        };
        tokio::spawn(async move {
            while let Some(first) = events_rx.recv().await {
                if let Ok(event) = &first {
                    debug!(paths = ?event.paths, "config change");
                }
                // Collect the rest of this burst (editors write several events per save).
                tokio::time::sleep(DEBOUNCE).await;
                while events_rx.try_recv().is_ok() {}
                if changed.send(()).is_err() {
                    break;
                }
            }
        });
        Self {
            watcher,
            counts: HashMap::new(),
        }
    }

    /// Adds one reference to each folder that exists, watching folders not yet watched.
    pub(crate) fn acquire(&mut self, dirs: &[PathBuf]) {
        for dir in dirs {
            let count = self.counts.entry(dir.clone()).or_insert(0);
            if *count == 0
                && let Some(watcher) = &mut self.watcher
                && let Err(e) = watcher.watch(dir, RecursiveMode::NonRecursive)
            {
                debug!(dir = %dir.display(), error = %e, "can't watch folder");
            }
            *count += 1;
        }
    }

    /// Drops one reference to each folder, unwatching folders nothing needs any more.
    pub(crate) fn release(&mut self, dirs: &[PathBuf]) {
        for dir in dirs {
            let Some(count) = self.counts.get_mut(dir) else {
                continue;
            };
            *count -= 1;
            if *count == 0 {
                self.counts.remove(dir);
                if let Some(watcher) = &mut self.watcher {
                    let _ = watcher.unwatch(dir);
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn watched(&self) -> Vec<PathBuf> {
        let mut dirs: Vec<_> = self.counts.keys().cloned().collect();
        dirs.sort();
        dirs
    }
}

/// The folders to watch for one place: each config folder that exists, plus the folder it
/// would appear in, so a newly created `.harness/` is noticed.
pub(crate) fn dirs_for(
    global_dir: &Path,
    workspace: Option<&Path>,
    project: Option<&Path>,
) -> Vec<PathBuf> {
    let mut dirs = vec![global_dir.to_path_buf()];
    for root in [workspace, project].into_iter().flatten() {
        dirs.push(root.to_path_buf());
        let harness = root.join(".harness");
        if harness.is_dir() {
            dirs.push(harness);
        }
    }
    dirs.retain(|d| d.is_dir());
    dirs.sort();
    dirs.dedup();
    dirs
}
