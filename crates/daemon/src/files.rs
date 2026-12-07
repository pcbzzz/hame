//! The `@` picker's file search: each folder's file list is walked once and reused while
//! fresh, then fuzzy-matched per query.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hame_proto::control::files::{FileMatch, FileMatches};
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};

use crate::tools::walker;

/// How long a walked file list is reused. A 72k-file tree walks in 130–180 ms against 5 ms
/// to match it, too slow for every keystroke; files made since show up after this.
const FRESH: Duration = Duration::from_secs(5);

/// The most files a folder's list holds, so a picker opened in a home folder stays quick.
const MAX_FILES: usize = 200_000;

/// File lists by folder, shared by every connection.
#[derive(Debug, Default)]
pub(crate) struct FileIndex {
    listings: Mutex<HashMap<PathBuf, Arc<Listing>>>,
}

#[derive(Debug)]
struct Listing {
    paths: Vec<String>,
    truncated: bool,
    walked: Instant,
}

impl FileIndex {
    /// The `limit` best matches for `query` among the files under `dir`. Blocks while
    /// walking, so it runs off the async threads.
    pub fn search(&self, dir: &Path, query: &str, limit: usize) -> FileMatches {
        let listing = self.listing(dir);
        let pattern = Pattern::parse(query, CaseMatching::Smart, Normalization::Smart);
        let mut matcher = Matcher::new(Config::DEFAULT.match_paths());
        let mut chars = Vec::new();

        let mut scored: Vec<(u32, &String)> = listing
            .paths
            .iter()
            .filter_map(|path| {
                let score = pattern.score(Utf32Str::new(path, &mut chars), &mut matcher)?;
                Some((score, path))
            })
            .collect();
        scored.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then(a.1.len().cmp(&b.1.len()))
                .then(a.1.cmp(b.1))
        });

        let files = scored
            .into_iter()
            .take(limit)
            .map(|(_, path)| {
                let mut indices = Vec::new();
                pattern.indices(Utf32Str::new(path, &mut chars), &mut matcher, &mut indices);
                indices.sort_unstable();
                indices.dedup();
                FileMatch {
                    path: path.clone(),
                    indices,
                }
            })
            .collect();

        FileMatches {
            files,
            truncated: listing.truncated,
        }
    }

    /// `dir`'s file list: the stored one while fresh, else a new walk, which also drops
    /// every stale list.
    fn listing(&self, dir: &Path) -> Arc<Listing> {
        if let Some(listing) = self.listings.lock().unwrap().get(dir)
            && listing.walked.elapsed() < FRESH
        {
            return Arc::clone(listing);
        }

        let listing = Arc::new(Listing::walk(dir));
        let mut listings = self.listings.lock().unwrap();
        listings.retain(|_, l| l.walked.elapsed() < FRESH);
        listings.insert(dir.to_path_buf(), Arc::clone(&listing));

        listing
    }
}

impl Listing {
    /// The files under `dir`, relative to it, following ignore files.
    fn walk(dir: &Path) -> Self {
        let paths = Mutex::new(Vec::new());
        let truncated = AtomicBool::new(false);

        walker(dir, true).build_parallel().run(|| {
            Box::new(|entry| {
                let Ok(entry) = entry else {
                    return ignore::WalkState::Continue;
                };
                if !entry.file_type().is_some_and(|t| t.is_file()) {
                    return ignore::WalkState::Continue;
                }
                let mut paths = paths.lock().unwrap();
                if paths.len() == MAX_FILES {
                    truncated.store(true, Ordering::Relaxed);
                    return ignore::WalkState::Quit;
                }
                if let Ok(path) = entry.path().strip_prefix(dir) {
                    paths.push(path.display().to_string());
                }
                ignore::WalkState::Continue
            })
        });

        Self {
            paths: paths.into_inner().unwrap(),
            truncated: truncated.into_inner(),
            walked: Instant::now(),
        }
    }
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

        let found = FileIndex::default().search(dir.path(), "main", 10);

        let paths: Vec<_> = found
            .files
            .iter()
            .map(|f| f.path.replace('\\', "/"))
            .collect();
        assert_eq!(paths, ["src/main.rs"]);
    }
}
