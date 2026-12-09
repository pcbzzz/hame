//! What each session has read: a file's size and content hash when the session last read
//! or wrote it. Writing or editing a file requires a read, and a file
//! that changed since is never overwritten unseen (docs/architecture/tools.md). Each file
//! seen also counts as used for the `@` picker's ranking.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use hame_proto::control::session::SessionId;

use crate::files::FileIndex;

#[derive(Debug, Default)]
pub(crate) struct FileStates {
    seen: Mutex<HashMap<(SessionId, PathBuf), Seen>>,
    index: Arc<FileIndex>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Seen {
    len: u64,
    hash: u64,
    /// Whether the whole file was read (not a range of lines).
    whole: bool,
}

/// How a file compares with what the session last saw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    /// The session never read it.
    NotRead,
    /// Unchanged since the session read it, completely or in part.
    Unchanged { whole: bool },
    /// Someone changed it since (the user, a formatter, another session).
    Changed,
}

impl FileStates {
    pub(crate) fn new(index: Arc<FileIndex>) -> Self {
        Self {
            seen: Mutex::default(),
            index,
        }
    }

    /// Records that the session saw `content` of `path` (by reading or writing it).
    pub(crate) fn saw(&self, session: SessionId, path: &Path, content: &[u8], whole: bool) {
        let seen = Seen {
            len: content.len() as u64,
            hash: hash(content),
            whole,
        };
        {
            let mut map = self.seen.lock().expect("file states poisoned");
            let entry = map.entry((session, path.to_path_buf())).or_insert(seen);
            // A partial read after a whole one, of the same content, keeps it whole.
            let whole = whole || (entry.whole && entry.hash == seen.hash);
            *entry = Seen { whole, ..seen };
        }

        self.index.used(path);
    }

    /// Compares the file on disk (`current`) with what the session last saw.
    pub(crate) fn status(&self, session: SessionId, path: &Path, current: &[u8]) -> Status {
        let map = self.seen.lock().expect("file states poisoned");
        let Some(seen) = map.get(&(session, path.to_path_buf())) else {
            return Status::NotRead;
        };
        if seen.len == current.len() as u64 && seen.hash == hash(current) {
            Status::Unchanged { whole: seen.whole }
        } else {
            Status::Changed
        }
    }
}

fn hash(content: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    content.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn tracks_reads_per_session() {
        let path = Path::new("/a.txt");
        let states = FileStates::default();
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        assert_eq!(states.status(a, path, b"one"), Status::NotRead);
        states.saw(a, path, b"one", false);
        assert_eq!(
            states.status(a, path, b"one"),
            Status::Unchanged { whole: false }
        );
        states.saw(a, path, b"one", true);
        states.saw(a, path, b"one", false);
        assert_eq!(
            states.status(a, path, b"one"),
            Status::Unchanged { whole: true }
        );
        assert_eq!(states.status(a, path, b"two"), Status::Changed);
        assert_eq!(states.status(b, path, b"one"), Status::NotRead);
    }
}
