//! PowerShell: runs a PowerShell command under the supervisor, like Bash, on Windows
//! (docs/architecture/tools.md#powershell).

use std::sync::Arc;

use futures_util::future::BoxFuture;
use hame_proto::conversation::ToolDef;
use serde_json::{Value, json};

use super::{Access, Tool, ToolContext, ToolOutput, bash, def};
use crate::commands::powershell::Edition;
use crate::commands::{CommandService, RunShell};

pub(crate) struct PowerShellTool {
    pub commands: Arc<CommandService>,
    pub edition: Edition,
}

impl Tool for PowerShellTool {
    fn def(&self) -> ToolDef {
        let edition = match self.edition {
            Edition::Desktop => {
                "This is Windows PowerShell 5.1: there's no `&&` or `||` (write `A; if ($?) { B }`), \
                 no `?:`, `??` or `?.`, and `Set-Content` writes the system code page unless given \
                 `-Encoding utf8`. Redirecting a program's stderr inside PowerShell (`2>&1`) turns \
                 its lines into errors; stderr is captured anyway."
            }
            Edition::Core => "This is PowerShell 7: `&&`, `||`, `?:` and `??` work.",
        };
        let description = format!(
            "Run a PowerShell command, without a profile and with no console to prompt on. It \
             starts in the folder the last successful command ended in (inside the working \
             directory), or the working directory; variables and functions don't carry over \
             between calls. {edition} Use PowerShell syntax, not bash: `$env:NAME` for \
             variables, `Test-Path` rather than `[ -f ]`, `-Confirm:$false` where a cmdlet \
             would ask. The exit code is a program's own, else 1 if any cmdlet reported an \
             error. Output is stdout and stderr together, cut at 30,000 characters (the rest \
             stays in its output file). A command still running at its timeout keeps running \
             in the background. Use `run_in_background` for servers and other long commands: \
             you get an id and an output file to read, you're told when it ends, and TaskStop \
             stops it. Prefer the Read, Edit, Write, Glob and Grep tools for files."
        );

        def(
            "PowerShell",
            &description,
            json!({
                "command": {"type": "string", "description": "The PowerShell command to run"},
                "description": {"type": "string", "description": "What it does, in a few plain words, for the user"},
                "timeout": {"type": "number", "description": "In milliseconds: 120000 (2 minutes) if left out, at most 600000"},
                "run_in_background": {"type": "boolean", "description": "Run it in the background and return right away"},
            }),
            &["command"],
        )
    }

    fn access(&self, input: &Value, _ctx: &ToolContext) -> Access {
        Access::PowerShell(input["command"].as_str().unwrap_or_default().to_string())
    }

    fn result_limit(&self) -> Option<usize> {
        None
    }

    fn run(&self, input: Value, ctx: ToolContext) -> BoxFuture<'_, ToolOutput> {
        Box::pin(bash::run(&self.commands, RunShell::PowerShell, input, ctx))
    }

    fn outlives_restart(&self) -> bool {
        true
    }

    fn started<'a>(&'a self, ctx: &'a ToolContext) -> BoxFuture<'a, bool> {
        Box::pin(self.commands.known(&ctx.call))
    }

    fn interrupted(&self, ctx: &ToolContext) -> ToolOutput {
        bash::interrupted(&self.commands, ctx)
    }
}
