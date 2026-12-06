//! TaskStop: stops a background command the session started.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use hame_proto::conversation::ToolDef;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Access, Tool, ToolContext, ToolOutput, def, parse};
use crate::commands::CommandService;

pub(crate) struct TaskStop {
    pub commands: Arc<CommandService>,
}

#[derive(Deserialize)]
struct Input {
    task_id: String,
}

impl Tool for TaskStop {
    fn deferred(&self) -> bool {
        true
    }

    fn search_hint(&self) -> &'static str {
        "kill cancel background command process"
    }

    fn when_to_use(&self) -> Option<&'static str> {
        Some("Stop a background command")
    }

    fn def(&self) -> ToolDef {
        def(
            "TaskStop",
            "Stop a background command by its id: everything it started is stopped, politely \
             first, forcibly after 5 seconds.",
            json!({
                "task_id": {"type": "string", "description": "The background command's id"},
            }),
            &["task_id"],
        )
    }

    fn access(&self, _input: &Value, _ctx: &ToolContext) -> Access {
        // Stopping the session's own command never needs approval.
        Access::Other {
            needs_approval: false,
            read_only: false,
        }
    }

    fn run(&self, input: Value, ctx: ToolContext) -> BoxFuture<'_, ToolOutput> {
        Box::pin(async move {
            let input: Input = match parse(input) {
                Ok(input) => input,
                Err(output) => return output,
            };

            match self.commands.stop_task(ctx.session, &input.task_id).await {
                Ok(true) => ToolOutput::text(format!("Stopped {}.", input.task_id)),
                Ok(false) => ToolOutput::error(format!(
                    "There's no background command {} in this session.",
                    input.task_id
                )),
                Err(message) => ToolOutput::error(format!("Couldn't stop it: {message}")),
            }
        })
    }
}
