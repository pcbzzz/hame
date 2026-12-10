//! Sync: makes another node's copy of a project match this one
//! (docs/architecture/projects.md#getting-a-project-onto-another-node).

use std::sync::Arc;

use futures_util::future::BoxFuture;
use hame_proto::conversation::ToolDef;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Access, Tool, ToolContext, ToolOutput, def, parse};
use crate::project_sync::ProjectSync;

pub(crate) struct Sync {
    pub projects: Arc<ProjectSync>,
}

#[derive(Deserialize)]
struct Input {
    project: String,
    to: String,
}

impl Tool for Sync {
    fn deferred(&self) -> bool {
        true
    }

    fn search_hint(&self) -> &'static str {
        "copy send project another node machine git"
    }

    fn when_to_use(&self) -> Option<&'static str> {
        Some("Put a project's current state on another of the user's nodes")
    }

    fn def(&self) -> ToolDef {
        def(
            "Sync",
            "Make another of the user's nodes have this node's copy of a project exactly: \
             the same branch, commit and uncommitted changes. The first sync makes the copy, \
             in that node's default workspace. It refuses, changing nothing, if the other \
             copy changed since the last sync. Only git repos sync.",
            json!({
                "project": {
                    "type": "string",
                    "description": "The project's name, id or folder on this node"
                },
                "to": {"type": "string", "description": "The other node's name or key"},
            }),
            &["project", "to"],
        )
    }

    fn access(&self, _input: &Value, _ctx: &ToolContext) -> Access {
        // A sync to your own node can't lose anything; the receiving node applies its own
        // policy.
        Access::Other {
            needs_approval: false,
            read_only: false,
        }
    }

    fn run(&self, input: Value, _ctx: ToolContext) -> BoxFuture<'_, ToolOutput> {
        Box::pin(async move {
            let input: Input = match parse(input) {
                Ok(input) => input,
                Err(output) => return output,
            };

            match self.projects.send(&input.project, &input.to).await {
                Ok(synced) if synced.first_copy => ToolOutput::text(format!(
                    "Copied {} to {}, at {}.",
                    input.project, input.to, synced.path
                )),
                Ok(synced) => ToolOutput::text(format!(
                    "{} on {} now matches this node's, at {}.",
                    input.project, input.to, synced.path
                )),
                Err(e) => ToolOutput::error(format!("Didn't sync: {}", e.message)),
            }
        })
    }
}
