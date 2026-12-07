//! File search for the `@` picker (docs/architecture/clients.md).

use serde::{Deserialize, Serialize};

use super::Control;
use crate::rpc::Method;

/// Files under `dir` (absolute, on the daemon's machine) fuzzy-matching `query`, best first.
/// Ignore files are followed; an empty query lists the shallowest paths.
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
    /// Whether the folder held more files than are searched, so some were left out.
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileMatch {
    /// Relative to `dir`.
    pub path: String,
    /// The matched characters' positions in `path`, ascending, for highlighting.
    pub indices: Vec<u32>,
}
