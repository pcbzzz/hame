//! Syncing a project to another of your nodes (docs/architecture/projects.md#how-a-sync-works):
//! the source names the project and the node; the target fetches from the source and makes
//! its copy match.

use serde::{Deserialize, Serialize};

use super::Control;
use super::config::ProjectId;
use crate::rpc::Method;

/// Makes `to`'s copy of a project here match this one. Local clients only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectSend {
    /// The project's path, id or name.
    pub project: String,
    /// The node's name or key.
    pub to: String,
}

impl Method for ProjectSend {
    type Service = Control;
    const NAME: &'static str = "project.send";
    type Output = Synced;
}

/// What the source offers the target: fetch these and match them. Your other nodes only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectReceive {
    pub project: ProjectId,
    /// What a first copy's folder is called.
    pub name: String,
    /// The source's branch; `None` when its HEAD is detached.
    pub branch: Option<String>,
    /// The source's HEAD commit.
    pub head: String,
    /// The tree of the source's working tree.
    pub tree: String,
    /// The commit of the source's working tree, under `refs/hame/worktree`.
    pub worktree: String,
}

impl Method for ProjectReceive {
    type Service = Control;
    const NAME: &'static str = "project.receive";
    type Output = Synced;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Synced {
    /// The copy's folder on the target.
    pub path: String,
    /// Whether this sync made the copy.
    pub first_copy: bool,
}
