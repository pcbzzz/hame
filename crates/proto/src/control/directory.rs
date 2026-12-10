//! The session directory (docs/architecture/networking.md#the-session-directory-and-presence):
//! what each of your nodes says about itself, and when it last did.

use serde::{Deserialize, Serialize};

use super::Control;
use super::config::ProjectInfo;
use super::session::SessionInfo;
use crate::rpc::Method;

/// What a node publishes about itself; the body of its signed snapshot, as JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeInfo {
    pub name: String,
    pub os: String,
    pub arch: String,
    pub projects: Vec<ProjectInfo>,
    /// Its unarchived sessions.
    pub sessions: Vec<SessionInfo>,
}

/// Every node's newest snapshot, this one's included.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DirectoryList {}

impl Method for DirectoryList {
    type Service = Control;
    const NAME: &'static str = "directory.list";
    type Output = Directory;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Directory {
    /// This machine first.
    pub nodes: Vec<DirectoryNode>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectoryNode {
    pub key: String,
    /// Whether this is the machine answering.
    pub this: bool,
    /// Whether it published a snapshot in the last three minutes.
    pub online: bool,
    /// When its snapshot was made, in milliseconds since the Unix epoch by its clock.
    pub at: i64,
    pub info: NodeInfo,
}
