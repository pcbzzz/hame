//! Config files, read only when they change (modification time or size), keeping the last
//! good version of each when an edit makes it invalid.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use harness_config::{ConfigFile, Parsed};

/// What's known about one file right now.
#[derive(Debug, Clone, Default)]
pub(crate) struct FileState {
    /// The contents in effect: the current version, or the last good one if the current
    /// version is invalid. `None` if the file doesn't exist or never parsed.
    pub config: Option<ConfigFile>,
    pub unknown_keys: Vec<String>,
    /// Why the current version couldn't be used, if it couldn't.
    pub error: Option<String>,
}

#[derive(Debug, Default)]
struct Entry {
    stamp: Option<(SystemTime, u64)>,
    last_good: Option<Parsed>,
    error: Option<String>,
}

#[derive(Debug, Default)]
pub(crate) struct FileCache {
    entries: HashMap<PathBuf, Entry>,
}

impl FileCache {
    /// Returns the file's state, re-reading it only if it changed since last time.
    pub(crate) fn load(&mut self, path: &Path) -> FileState {
        let stamp = std::fs::metadata(path)
            .ok()
            .filter(|m| m.is_file())
            .map(|m| (m.modified().unwrap_or(SystemTime::UNIX_EPOCH), m.len()));
        let entry = self.entries.entry(path.to_path_buf()).or_default();
        if entry.stamp != stamp || (stamp.is_none() && entry.last_good.is_some()) {
            entry.stamp = stamp;
            match stamp {
                None => {
                    // Deleted (or never there): nothing applies.
                    entry.last_good = None;
                    entry.error = None;
                }
                Some(_) => match std::fs::read_to_string(path)
                    .map_err(|e| e.to_string())
                    .and_then(|t| ConfigFile::parse(&t).map_err(|e| e.to_string()))
                {
                    Ok(parsed) => {
                        entry.last_good = Some(parsed);
                        entry.error = None;
                    }
                    // Keep the last good version; report why the new one isn't used.
                    Err(e) => entry.error = Some(e),
                },
            }
        }
        FileState {
            config: entry.last_good.as_ref().map(|p| p.config.clone()),
            unknown_keys: entry
                .last_good
                .as_ref()
                .map(|p| p.unknown_keys.clone())
                .unwrap_or_default(),
            error: entry.error.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes and makes sure the modification time moves, so the cache sees the change
    /// even on filesystems with coarse timestamps.
    fn write(path: &Path, text: &str) {
        std::fs::write(path, text).unwrap();
        let later = SystemTime::now()
            + std::time::Duration::from_secs(
                std::fs::read_dir(path.parent().unwrap()).unwrap().count() as u64 + 1,
            );
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(later).unwrap();
    }

    #[test]
    fn reads_once_and_rereads_on_change() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut cache = FileCache::default();
        assert!(cache.load(&path).config.is_none(), "missing file");

        write(&path, "[model]\ndefault = \"a\"\n");
        assert_eq!(
            cache.load(&path).config.unwrap().model.default.as_deref(),
            Some("a")
        );

        write(&path, "[model]\ndefault = \"b\"\nextra = 1\n");
        let state = cache.load(&path);
        assert_eq!(state.config.unwrap().model.default.as_deref(), Some("b"));
        assert_eq!(state.unknown_keys, vec!["model.extra"]);
    }

    #[test]
    fn an_invalid_edit_keeps_the_last_good_version() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut cache = FileCache::default();
        write(&path, "[model]\ndefault = \"good\"\n");
        cache.load(&path);
        write(&path, "[model\n");
        let state = cache.load(&path);
        assert_eq!(state.config.unwrap().model.default.as_deref(), Some("good"));
        assert!(state.error.is_some());

        // Invalid from the start: counts as absent, with the error.
        let fresh = dir.path().join("other.toml");
        write(&fresh, "[[[");
        let state = cache.load(&fresh);
        assert!(state.config.is_none());
        assert!(state.error.is_some());
    }

    #[test]
    fn deleting_a_file_removes_its_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut cache = FileCache::default();
        write(&path, "[model]\ndefault = \"a\"\n");
        cache.load(&path);
        std::fs::remove_file(&path).unwrap();
        assert!(cache.load(&path).config.is_none());
    }
}
