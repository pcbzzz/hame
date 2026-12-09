//! File search for the `@` picker (docs/architecture/clients.md).

use serde::{Deserialize, Serialize};

use super::Control;
use crate::rpc::{Done, Method};

/// Files of the project containing `dir` (absolute, on the daemon's machine) fuzzy-matching
/// `query` with typos allowed, best first: recently used and changed files rank higher.
/// Ignore files are followed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilesSearch {
    pub dir: String,
    pub query: String,
    pub limit: u32,
}

impl Method for FilesSearch {
    type Service = Control;
    const NAME: &'static str = "files.search";
    type Output = FileMatches;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileMatches {
    pub files: Vec<FileMatch>,
    /// Whether the project's first scan is still going: asking again finds more.
    pub scanning: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileMatch {
    /// Relative to `dir` when inside it, else absolute.
    pub path: String,
    /// The matched characters' positions in `path`, ascending, for highlighting.
    pub indices: Vec<u32>,
}

/// Tells the daemon a file was picked, so it ranks first in later searches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilesPicked {
    /// The `dir` the search was for.
    pub dir: String,
    /// The match's path, as the search gave it.
    pub path: String,
}

impl Method for FilesPicked {
    type Service = Control;
    const NAME: &'static str = "files.picked";
    type Output = Done;
}
