//! The interface tools implement. The real tools (Bash, Read, Edit, ...) come with the
//! tools system (docs/architecture/tools.md); until then a session has none, and tests use
//! fake ones.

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
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "used by the real tools, which come with the tools system"
        )
    )]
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
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "read by the real tools, which come with the tools system"
    )
)]
pub(crate) struct ToolContext {
    pub session: SessionId,
    pub working_dir: PathBuf,
}

pub(crate) type ToolFuture<'a> = Pin<Box<dyn Future<Output = ToolOutput> + Send + 'a>>;

/// A tool the model can call. Running calls are cancelled by dropping their future, which
/// is how an interrupt stops them.
pub(crate) trait Tool: Send + Sync {
    fn def(&self) -> ToolDef;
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
