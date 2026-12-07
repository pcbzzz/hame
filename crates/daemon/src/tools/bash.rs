//! Bash: runs a shell command under the supervisor, in the session's current folder, with
//! the session's snapshot of the user's shell (docs/architecture/tools.md#bash). Its
//! running and results are shared with PowerShell.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use hame_proto::conversation::ToolDef;
use hame_proto::supervisor::ProcessState;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Access, INTERRUPTED_TOOL, Tool, ToolContext, ToolOutput, def, parse};
use crate::commands::{CommandService, Outcome, Output, Run, RunShell};

/// How long a foreground command runs before it moves to the background.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(2 * 60);
const MAX_TIMEOUT: Duration = Duration::from_secs(10 * 60);

pub(crate) struct Bash {
    pub commands: Arc<CommandService>,
}

#[derive(Deserialize)]
struct Input {
    command: String,
    /// Milliseconds.
    timeout: Option<u64>,
    #[serde(default)]
    run_in_background: bool,
}

impl Tool for Bash {
    fn def(&self) -> ToolDef {
        def(
            "Bash",
            "Run a shell command in the user's shell, with their environment, aliases and \
             functions. It starts in the folder the last successful command ended in (inside \
             the working directory), or the working directory; variables and other shell \
             state don't carry over between calls. Output is stdout and stderr together, cut \
             at 30,000 characters (the rest stays in its output file). A command still \
             running at its timeout keeps running in the background. Use \
             `run_in_background` for servers and other long commands: you get an id and an \
             output file to read, you're told when it ends, and TaskStop stops it.",
            json!({
                "command": {"type": "string", "description": "The command to run"},
                "description": {"type": "string", "description": "What it does, in a few plain words, for the user"},
                "timeout": {"type": "number", "description": "In milliseconds: 120000 (2 minutes) if left out, at most 600000"},
                "run_in_background": {"type": "boolean", "description": "Run it in the background and return right away"},
            }),
            &["command"],
        )
    }

    fn access(&self, input: &Value, _ctx: &ToolContext) -> Access {
        Access::Command(input["command"].as_str().unwrap_or_default().to_string())
    }

    fn result_limit(&self) -> Option<usize> {
        None
    }

    fn run(&self, input: Value, ctx: ToolContext) -> BoxFuture<'_, ToolOutput> {
        Box::pin(run(&self.commands, RunShell::Bash, input, ctx))
    }

    fn outlives_restart(&self) -> bool {
        true
    }

    fn started<'a>(&'a self, ctx: &'a ToolContext) -> BoxFuture<'a, bool> {
        Box::pin(self.commands.known(&ctx.call))
    }

    fn interrupted(&self, ctx: &ToolContext) -> ToolOutput {
        interrupted(&self.commands, ctx)
    }
}

/// Runs a command tool's call in `shell`.
pub(super) async fn run(
    commands: &Arc<CommandService>,
    shell: RunShell,
    input: Value,
    ctx: ToolContext,
) -> ToolOutput {
    let input: Input = match parse(input) {
        Ok(input) => input,
        Err(output) => return output,
    };
    let timeout = input
        .timeout
        .map_or(DEFAULT_TIMEOUT, Duration::from_millis)
        .min(MAX_TIMEOUT);
    let run = Run {
        session: ctx.session,
        id: ctx.call.clone(),
        shell,
        command: input.command,
        background: input.run_in_background,
        by_user: false,
        timeout,
    };

    match commands.run(run, ctx.pause).await {
        Ok(outcome) => result(&ctx.call, outcome),
        Err(message) => ToolOutput::error(format!("The command couldn't run: {message}")),
    }
}

/// A command tool's result for a call an interrupt stopped: the output so far.
pub(super) fn interrupted(commands: &CommandService, ctx: &ToolContext) -> ToolOutput {
    let file = commands.output_file(ctx.session, &ctx.call);
    let output = Output::read(&file);
    let mut text = INTERRUPTED_TOOL.to_string();
    if !output.text.is_empty() {
        text.push_str("\nOutput so far:\n");
        text.push_str(&shown(&output, &file));
    }

    ToolOutput::error(text)
}

/// The call's result for how its command ended.
fn result(id: &str, outcome: Outcome) -> ToolOutput {
    let (output, problem) = match outcome {
        Outcome::Exited {
            state,
            output,
            file,
            problem,
        } => {
            let text = shown(&output, &file);
            let output = match state {
                ProcessState::Exited { code: Some(0), .. } => ToolOutput::text(text),
                ProcessState::Exited {
                    code: Some(code), ..
                } => ToolOutput::error(format!("Exit code {code}\n{text}")),
                ProcessState::Exited {
                    signal: Some(signal),
                    ..
                } => ToolOutput::error(format!("Ended by signal {signal}\n{text}")),
                ProcessState::Exited { .. } | ProcessState::Running => ToolOutput::text(text),
                ProcessState::Lost { .. } => ToolOutput::error(format!(
                    "The command was lost: the process supervisor stopped while it ran.\n{text}"
                )),
            };
            (output, problem)
        }
        Outcome::Background {
            file,
            timed_out,
            problem,
        } => {
            let how = match timed_out {
                true => {
                    "It was still running at its timeout, so it keeps running in the background"
                }
                false => "It's running in the background",
            };
            let text = format!(
                "{how} with id {id}. Its output goes to {}; you'll be told when it ends.",
                file.display()
            );
            (ToolOutput::text(text), problem)
        }
    };

    match problem {
        Some(problem) => with_note(
            output,
            &format!(
                "Note: the user's shell setup couldn't be loaded ({problem}), so commands run \
                 without their profile's environment, aliases and functions."
            ),
        ),
        None => output,
    }
}

/// Output as a result shows it, with a note of what was cut.
fn shown(output: &Output, file: &Path) -> String {
    let mut text = match output.text.is_empty() {
        true => "(no output)".to_string(),
        // Windows programs and PowerShell end lines with `\r\n`.
        false => output
            .text
            .replace("\r\n", "\n")
            .trim_end_matches('\n')
            .to_string(),
    };
    if output.lines_left > 0 {
        text.push_str(&format!(
            "\n\n… {} more lines not shown. The full output is in {}.",
            output.lines_left,
            file.display()
        ));
    }

    text
}

fn with_note(mut output: ToolOutput, note: &str) -> ToolOutput {
    output
        .content
        .push(hame_proto::conversation::Block::text(note));

    output
}
