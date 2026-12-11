//! Effective settings as clients see them: every value with where it came from.
//! See docs/architecture/config.md.

use serde::{Deserialize, Serialize};

use crate::control::Control;
use crate::rpc::{Done, Method, Streaming};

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
    /// Hame's own default.
    Builtin,
    /// `~/.config/hame/config.toml`: only you control it.
    Global,
    /// `<workspace>/.hame/config.toml`
    Workspace,
    /// `<project>/.hame/config.toml`
    Project,
    /// `<project>/.hame/config.local.toml`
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
    /// `provider/model`. Unset means the first provider's default model.
    pub model: Option<Sourced<String>>,
    pub reasoning: Option<Sourced<String>>,
    /// Models to move to, in order, when the current one hits a limit.
    pub fallback: Option<Sourced<Vec<String>>>,
    /// The conversation's size in tokens past which it's compacted. Unset means the
    /// daemon's default.
    pub compaction_threshold: Option<Sourced<u64>>,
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

/// A project's identity across your nodes; locally a project is keyed by its path (D78).
pub type ProjectId = uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectInfo {
    pub path: String,
    /// The same in every copy hame makes on your other nodes.
    pub id: ProjectId,
    /// Milliseconds since the Unix epoch.
    pub added_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceInfo {
    pub path: String,
}

/// The settings that apply in a folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigResolve {
    pub path: String,
}

impl Method for ConfigResolve {
    type Service = Control;
    const NAME: &'static str = "config.resolve";
    type Output = Resolution;
}

/// The settings that apply in a folder, then again whenever its config changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigSubscribe {
    pub path: String,
}

impl Method for ConfigSubscribe {
    type Service = Control;
    const NAME: &'static str = "config.subscribe";
    type Output = Done;
}

impl Streaming for ConfigSubscribe {
    type Item = Resolution;
}

/// Adds (and so trusts) a project folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectAdd {
    pub path: String,
}

impl Method for ProjectAdd {
    type Service = Control;
    const NAME: &'static str = "project.add";
    type Output = ProjectInfo;
}

/// Stops trusting a project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectRemove {
    pub path: String,
}

impl Method for ProjectRemove {
    type Service = Control;
    const NAME: &'static str = "project.remove";
    type Output = ProjectInfo;
}

/// The projects you've added.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProjectList {}

impl Method for ProjectList {
    type Service = Control;
    const NAME: &'static str = "project.list";
    type Output = Projects;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Projects {
    pub projects: Vec<ProjectInfo>,
}

/// Registers a workspace in the global config; answers with the workspaces now listed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceAdd {
    pub path: String,
}

impl Method for WorkspaceAdd {
    type Service = Control;
    const NAME: &'static str = "workspace.add";
    type Output = Workspaces;
}

/// Removes a workspace from the global config; answers with the workspaces left.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceRemove {
    pub path: String,
}

impl Method for WorkspaceRemove {
    type Service = Control;
    const NAME: &'static str = "workspace.remove";
    type Output = Workspaces;
}

/// The registered workspaces.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WorkspaceList {}

impl Method for WorkspaceList {
    type Service = Control;
    const NAME: &'static str = "workspace.list";
    type Output = Workspaces;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workspaces {
    pub workspaces: Vec<WorkspaceInfo>,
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
