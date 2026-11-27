//! The folders a shell finds programs in, so a wrapper named by path (`/usr/bin/nice`) is
//! known to be the one its bare name would find.

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

/// The absolute folders of a `PATH`, normalized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchPath(Vec<PathBuf>);

impl SearchPath {
    /// Reads a `PATH` value. Relative entries (`.`, or an empty one) are left out: they'd let
    /// `./nice` pass for `nice`.
    pub fn new(path: &OsStr) -> SearchPath {
        let folders = std::env::split_paths(path)
            .filter(|folder| folder.is_absolute())
            .map(|folder| Self::normalize(&folder))
            .collect();

        SearchPath(folders)
    }

    /// Whether `word` names a program the way a shell finds it: a bare name, or an absolute
    /// path into one of these folders.
    pub(crate) fn finds(&self, word: &str) -> bool {
        if !word.contains('/') {
            return true;
        }
        let path = Path::new(word);
        let Some(folder) = path.parent().filter(|_| path.is_absolute()) else {
            return false;
        };

        self.0.contains(&Self::normalize(folder))
    }

    /// `path` with `.` and `..` resolved by name, without touching the file system.
    fn normalize(path: &Path) -> PathBuf {
        let mut out = PathBuf::new();
        for component in path.components() {
            match component {
                Component::ParentDir => {
                    out.pop();
                }
                Component::CurDir => {}
                other => out.push(other),
            }
        }

        out
    }
}
