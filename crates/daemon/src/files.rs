//! The `@` picker's file search, on fff: one picker per project, watching its files while
//! the project is in use and dropped once it has gone unused for the configured time.
//! Files you pick and files the agent reads or edits rank first, from a frecency database
//! that outlives the pickers.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use fff_search::frecency::FrecencyTracker;
use fff_search::{
    FFFMode, FilePicker, FilePickerOptions, FuzzySearchOptions, GitRecencyConfig, PaginationArgs,
    QueryParser, SharedFilePicker, SharedFrecency,
};
use hame_config::file::StopWatching;
use hame_proto::control::files::{FileMatch, FileMatches};
use tracing::warn;

/// How long a search waits for a new picker's first scan before answering with what it has.
const SCAN_WAIT: Duration = Duration::from_secs(1);

/// Pickers by project folder, shared by every connection and the file tools.
#[derive(Debug)]
pub(crate) struct FileIndex {
    pickers: Mutex<HashMap<PathBuf, Entry>>,
    frecency: SharedFrecency,
}

#[derive(Debug)]
struct Entry {
    picker: SharedFilePicker,
    /// Open sessions in the project; it isn't dropped while any are.
    holds: usize,
    last_used: Instant,
}

/// Keeps a project's picker while an open session is in it.
#[derive(Debug)]
pub(crate) struct Hold {
    index: Arc<FileIndex>,
    root: PathBuf,
}

impl Drop for Hold {
    fn drop(&mut self) {
        if let Some(entry) = self.index.pickers().get_mut(&self.root) {
            entry.holds -= 1;
            entry.last_used = Instant::now();
        }
    }
}

impl Default for FileIndex {
    /// An index without a frecency database.
    fn default() -> Self {
        Self::new(SharedFrecency::noop())
    }
}

impl FileIndex {
    fn new(frecency: SharedFrecency) -> Self {
        Self {
            pickers: Mutex::new(HashMap::new()),
            frecency,
        }
    }

    /// An index ranking by the frecency database in `dir`, or without one if it can't be
    /// opened.
    pub fn open(dir: &Path) -> Self {
        let frecency = SharedFrecency::default();
        let opened = FrecencyTracker::open(dir)
            .map_err(|e| e.to_string())
            .and_then(|tracker| frecency.init(tracker).map_err(|e| e.to_string()));
        if let Err(e) = opened {
            warn!(error = %e, dir = %dir.display(), "no frecency database: recently used files won't rank first");
        }

        Self::new(frecency)
    }

    /// Keeps `root`'s picker, starting it if there's none, until the hold is dropped.
    pub fn hold(self: &Arc<Self>, root: PathBuf) -> Result<Hold, String> {
        self.picker(&root, |entry| entry.holds += 1)?;

        Ok(Hold {
            index: Arc::clone(self),
            root,
        })
    }

    /// The `limit` best matches for `query` among `root`'s files, as paths relative to
    /// `dir` when they're inside it, else absolute. Blocks, so it runs off the async
    /// threads.
    pub fn search(
        &self,
        root: &Path,
        dir: &Path,
        query: &str,
        limit: usize,
    ) -> Result<FileMatches, String> {
        let shared = self.picker(root, |_| {})?;
        let scanning = !shared.wait_for_scan(SCAN_WAIT);
        let guard = shared.read().map_err(|e| e.to_string())?;
        let Some(picker) = guard.as_ref() else {
            return Ok(FileMatches {
                files: Vec::new(),
                scanning,
            });
        };
        let options = FuzzySearchOptions {
            max_threads: 0,
            current_file: None,
            project_path: None,
            combo_boost_score_multiplier: 0,
            min_combo_count: 0,
            pagination: PaginationArgs { offset: 0, limit },
        };

        let parsed = QueryParser::default().parse(query);
        let found = picker.fuzzy_search(&parsed, None, options);
        let files = found
            .items
            .iter()
            .zip(&found.match_byte_offsets)
            .map(|(item, ranges)| shown(root, dir, &item.relative_path(picker), ranges))
            .collect();

        Ok(FileMatches { files, scanning })
    }

    /// Records that `path` was used (picked, read or edited), so it ranks first in its
    /// project's searches. Blocks on the database write.
    pub fn used(&self, path: &Path) {
        let Ok(guard) = self.frecency.read() else {
            return;
        };
        let Some(tracker) = guard.as_ref() else {
            return;
        };
        if let Err(e) = tracker.track_access(path) {
            warn!(error = %e, path = %path.display(), "couldn't record a used file");
            return;
        }

        let pickers: Vec<SharedFilePicker> = self
            .pickers()
            .iter()
            .filter(|(root, _)| path.starts_with(root))
            .map(|(_, entry)| entry.picker.clone())
            .collect();
        for shared in pickers {
            if let Ok(mut picker) = shared.write()
                && let Some(picker) = picker.as_mut()
                && let Err(e) = picker.update_single_file_frecency(path, tracker)
            {
                warn!(error = %e, path = %path.display(), "couldn't rank a used file");
            }
        }
    }

    /// Drops the pickers of projects unused for longer than `after`, which stops their
    /// watchers and frees their indexes.
    pub fn drop_unused(&self, after: StopWatching) {
        let StopWatching::After(after) = after else {
            return;
        };
        let unused: Vec<SharedFilePicker> = {
            let mut pickers = self.pickers();
            pickers
                .extract_if(|_, e| e.holds == 0 && e.last_used.elapsed() >= after)
                .map(|(_, entry)| entry.picker)
                .collect()
        };

        // Outside the write lock: the watcher's last batch of events takes it.
        for shared in unused {
            let taken = shared.write().ok().and_then(|mut picker| picker.take());
            if let Some(mut picker) = taken {
                picker.cancel();
                picker.stop_background_monitor();
            }
        }
    }

    /// `root`'s picker, after `touch` updates its entry; a new one starts scanning and
    /// watching in the background.
    fn picker(
        &self,
        root: &Path,
        touch: impl FnOnce(&mut Entry),
    ) -> Result<SharedFilePicker, String> {
        let mut pickers = self.pickers();
        if let Some(entry) = pickers.get_mut(root) {
            entry.last_used = Instant::now();
            touch(entry);
            return Ok(entry.picker.clone());
        }

        let picker = SharedFilePicker::default();
        let options = FilePickerOptions {
            base_path: root.display().to_string(),
            mode: FFFMode::Ai,
            watch: true,
            git_recency: GitRecencyConfig::default(),
            ..Default::default()
        };
        FilePicker::new_with_shared_state(picker.clone(), self.frecency.clone(), options)
            .map_err(|e| e.to_string())?;
        let mut entry = Entry {
            picker: picker.clone(),
            holds: 0,
            last_used: Instant::now(),
        };
        touch(&mut entry);
        pickers.insert(root.to_path_buf(), entry);

        Ok(picker)
    }

    fn pickers(&self) -> std::sync::MutexGuard<'_, HashMap<PathBuf, Entry>> {
        self.pickers.lock().expect("pickers poisoned")
    }
}

/// A match as the client shows it: the path relative to `dir` when inside it (else
/// absolute), and the matched characters' positions in that path.
fn shown(root: &Path, dir: &Path, relative: &str, ranges: &[(u32, u32)]) -> FileMatch {
    let absolute = root.join(relative);
    let path = match absolute.strip_prefix(dir) {
        Ok(inside) => inside.display().to_string(),
        Err(_) => absolute.display().to_string(),
    };
    // Both shapes share `relative`'s tail: a byte in `path` is this far from the same byte
    // in `relative`.
    let shift = relative.len() as isize - path.len() as isize;
    let indices = path
        .char_indices()
        .enumerate()
        .filter(|(_, (byte, _))| {
            let at = *byte as isize + shift;
            ranges
                .iter()
                .any(|&(start, end)| at >= start as isize && at < end as isize)
        })
        .map(|(index, _)| index as u32)
        .collect();

    FileMatch { path, indices }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_picker_leaves_out_ignored_files() {
        let dir = tempfile::tempdir().unwrap();
        for file in ["src/main.rs", "target/debug/main.rs"] {
            let path = dir.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }
        std::fs::write(dir.path().join(".gitignore"), "target/\n").unwrap();

        let found = FileIndex::default()
            .search(dir.path(), dir.path(), "main", 10)
            .unwrap();

        let paths: Vec<_> = found
            .files
            .iter()
            .map(|f| f.path.replace('\\', "/"))
            .collect();
        assert_eq!(paths, ["src/main.rs"]);
    }

    #[test]
    fn a_file_used_repeatedly_ranks_above_an_equal_match() {
        let (dir, db) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        for file in ["a/config.rs", "b/config.rs"] {
            let path = dir.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }
        let index = FileIndex::open(db.path());
        index.search(dir.path(), dir.path(), "", 1).unwrap();

        // One use is worth 1% of a match's score, which rounds to nothing for a short
        // path; a read and an edit, or a couple of picks, outweigh a tie.
        for _ in 0..3 {
            index.used(&dir.path().join("b/config.rs"));
        }
        let found = index.search(dir.path(), dir.path(), "config", 2).unwrap();

        assert_eq!(found.files[0].path.replace('\\', "/"), "b/config.rs");
    }
}
