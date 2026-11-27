//! The interface tools implement, and the set a session can use
//! (docs/architecture/tools.md).

use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use harness_proto::conversation::{Block, ToolDef};
use harness_proto::session::SessionId;
use serde_json::Value;

/// What a tool call produced.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ToolOutput {
    pub content: Vec<Block>,
    pub is_error: bool,
}

impl ToolOutput {
    #[cfg_attr(not(test), expect(dead_code, reason = "for the built-in tools"))]
    pub(crate) fn text(text: impl Into<String>) -> Self {
        Self {
            content: vec![Block::text(text)],
            is_error: false,
        }
    }

    pub(crate) fn error(text: impl Into<String>) -> Self {
        Self {
            content: vec![Block::text(text)],
            is_error: true,
        }
    }
}

/// Where a call runs.
#[derive(Debug, Clone)]
#[cfg_attr(not(test), expect(dead_code, reason = "for the built-in tools"))]
pub(crate) struct ToolContext {
    pub session: SessionId,
    pub working_dir: PathBuf,
}

pub(crate) type ToolFuture<'a> = Pin<Box<dyn Future<Output = ToolOutput> + Send + 'a>>;

/// What a call would touch, for the permission check.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(test), expect(dead_code, reason = "for the built-in tools"))]
pub(crate) enum Access {
    /// Run a shell command.
    Command(String),
    /// Read a file (absolute).
    Read(PathBuf),
    /// Create, change or delete a file (absolute).
    Write(PathBuf),
    /// Anything else, decided by the tool's name.
    Other {
        /// False for tools that never need approval (the task list, ToolSearch).
        needs_approval: bool,
        /// Whether it only reads (allowed in read-only mode).
        read_only: bool,
    },
}

impl Access {
    /// What the call would do, for a permission prompt: the command, the path, or the
    /// tool's input.
    pub(crate) fn detail(&self, input: &Value) -> String {
        match self {
            Access::Command(command) => command.clone(),
            Access::Read(path) | Access::Write(path) => path.display().to_string(),
            Access::Other { .. } => input.to_string(),
        }
    }
}

/// A tool the model can call. Running calls are cancelled by dropping their future, which
/// is how an interrupt stops them.
pub(crate) trait Tool: Send + Sync {
    fn def(&self) -> ToolDef;

    /// What a call with this input would touch. Tools that don't say need approval.
    fn access(&self, _input: &Value, _ctx: &ToolContext) -> Access {
        Access::Other {
            needs_approval: true,
            read_only: false,
        }
    }

    fn run(&self, input: Value, ctx: ToolContext) -> ToolFuture<'_>;
}

/// The tools a session can use, by name.
#[derive(Default, Clone)]
pub(crate) struct Tools {
    by_name: BTreeMap<String, Arc<dyn Tool>>,
}

impl std::fmt::Debug for Tools {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.by_name.keys()).finish()
    }
}

impl Tools {
    #[cfg(test)]
    pub(crate) fn with(tools: Vec<Arc<dyn Tool>>) -> Self {
        Self {
            by_name: tools.into_iter().map(|t| (t.def().name, t)).collect(),
        }
    }

    pub(crate) fn defs(&self) -> Vec<ToolDef> {
        self.by_name.values().map(|t| t.def()).collect()
    }

    pub(crate) fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.by_name.get(name).cloned()
    }
}
