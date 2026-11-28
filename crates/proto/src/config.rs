//! Effective settings as clients see them: every value with where it came from.
//! See docs/architecture/config.md.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Permission modes, ordered from strictest to loosest (D38).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    ReadOnly,
    Ask,
    AcceptEdits,
    Auto,
    AllowAll,
}

impl PermissionMode {
    /// Whether `self` allows more than `other` does.
    pub fn looser_than(self, other: PermissionMode) -> bool {
        self > other
    }
}

/// Where a setting can come from, least to most specific.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// Harness's own default.
    Builtin,
    /// `~/.config/harness/config.toml`: only you control it.
    Global,
    /// `<workspace>/.harness/config.toml`
    Workspace,
    /// `<project>/.harness/config.toml`
    Project,
    /// `<project>/.harness/config.local.toml`
    ProjectLocal,
    /// Chosen for one session in a client.
    Session,
}

impl Level {
    /// Whether settings at this level may grant permissions (allow rules, looser modes).
    /// Repo files never can (D68).
    pub fn may_grant(self) -> bool {
        matches!(self, Level::Builtin | Level::Global | Level::Session)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    pub level: Level,
    /// The file the value came from, if any.
    pub file: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sourced<T> {
    pub value: T,
    pub source: Source,
}

/// The settings that apply in one place, after merging every level.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub model: Sourced<String>,
    pub reasoning: Option<Sourced<String>>,
    /// Chosen credential id per provider.
    pub credentials: BTreeMap<String, Sourced<String>>,
    pub mode: Sourced<PermissionMode>,
    pub allow: Vec<Sourced<String>>,
    pub ask: Vec<Sourced<String>>,
    pub deny: Vec<Sourced<String>>,
    /// Custom instructions, in level order.
    pub instructions: Vec<Sourced<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProblemKind {
    /// The file couldn't be used (its last good version applies, if there is one).
    Error,
    /// Something in the file was ignored (unknown key, a grant from a repo file, ...).
    Warning,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigProblem {
    pub kind: ProblemKind,
    pub file: String,
    pub message: String,
}

/// What applies for a working directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resolution {
    pub working_dir: String,
    pub workspace: Option<String>,
    /// The trusted project containing the working directory, if any.
    pub project: Option<String>,
    /// When the working directory isn't in a trusted project: the folder that would be
    /// added (and trusted) as its project. Nothing in it is read until then.
    pub untrusted: Option<String>,
    pub settings: Settings,
    pub problems: Vec<ConfigProblem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectInfo {
    pub path: String,
    /// Milliseconds since the Unix epoch.
    pub added_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceInfo {
    pub path: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reordering_modes_would_let_a_repo_file_loosen_the_mode() {
        use PermissionMode::*;
        assert!(AllowAll.looser_than(Ask));
        assert!(Ask.looser_than(ReadOnly));
        assert!(!ReadOnly.looser_than(Ask));
        assert!(!Ask.looser_than(Ask));
    }

    #[test]
    fn repo_config_can_never_grant_permissions() {
        assert!(Level::Global.may_grant());
        assert!(Level::Session.may_grant());
        for repo in [Level::Workspace, Level::Project, Level::ProjectLocal] {
            assert!(!repo.may_grant(), "{repo:?}");
        }
    }
}
