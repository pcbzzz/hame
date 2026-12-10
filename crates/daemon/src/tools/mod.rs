//! The interface tools implement, the built-in tools, and the set a session can use
//! (docs/architecture/tools.md). Names, inputs, limits and result shapes follow Claude
//! Code's tools (D75); descriptions and messages are our own wording.

mod bash;
mod edit;
mod files;
mod glob;
mod grep;
mod powershell;
mod question;
mod read;
mod search;
mod sync;
mod task_stop;
mod tasks;
mod write;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures_util::future::BoxFuture;
use hame_permissions::{Context, Decision, Request};
use hame_proto::control::session::{Question, SessionId};
use hame_proto::conversation::{Block, ToolDef};
use hame_shell::powershell::Parsed;
use hame_store::{Blobs, Store};
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::watch;

use crate::commands::CommandService;

pub(crate) use files::FileStates;
pub(crate) use question::{ANSWERS, AskUserQuestion};

/// What a tool call produced.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ToolOutput {
    pub content: Vec<Block>,
    pub is_error: bool,
}

impl ToolOutput {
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

/// Which call it is and where it runs.
#[derive(Debug, Clone)]
pub(crate) struct ToolContext {
    pub session: SessionId,
    /// The tool call's id.
    pub call: String,
    /// The session's current folder.
    pub working_dir: PathBuf,
    /// Set for a restart: a command left running is picked up by the next daemon.
    pub pause: watch::Receiver<bool>,
}

impl ToolContext {
    /// The context for one call of a batch.
    pub(crate) fn for_call(&self, id: &str) -> Self {
        Self {
            call: id.to_string(),
            ..self.clone()
        }
    }
}

/// What a call would touch, for the permission check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Access {
    /// Run a shell command.
    Command(String),
    /// Run a PowerShell command.
    PowerShell(String),
    /// Read a file or folder (absolute).
    Read(PathBuf),
    /// Create, change or delete a file (absolute).
    Write(PathBuf),
    /// Ask a person these questions; the call runs with their answers. An input that
    /// can't be asked says why.
    Question(Result<Vec<Question>, String>),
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
            Access::Command(command) | Access::PowerShell(command) => command.clone(),
            Access::Read(path) | Access::Write(path) => path.display().to_string(),
            Access::Question(_) | Access::Other { .. } => input.to_string(),
        }
    }

    /// Decides a call to `tool` with this access under `ctx`'s rules and mode. A PowerShell
    /// command comes with how PowerShell's parser read it.
    pub(crate) fn decide(&self, tool: &str, ctx: &Context, parsed: Option<&Parsed>) -> Decision {
        let request = match self {
            Access::Command(command) => Request::Command(command),
            Access::PowerShell(_) => Request::PowerShell(
                parsed.expect("PowerShell commands are parsed before they're decided"),
            ),
            Access::Read(path) => Request::Read(path),
            Access::Write(path) => Request::Write(path),
            // Asking touches nothing; only a rule naming the tool can stop it.
            Access::Question(_) => Request::Tool {
                name: tool,
                needs_approval: false,
                read_only: true,
            },
            Access::Other {
                needs_approval,
                read_only,
            } => Request::Tool {
                name: tool,
                needs_approval: *needs_approval,
                read_only: *read_only,
            },
        };

        ctx.decide(request)
    }
}

/// The result recorded for a tool call that was stopped or never ran because the user
/// interrupted.
pub(crate) const INTERRUPTED_TOOL: &str = "[The user interrupted this tool call]";

/// Results longer than this (in characters) are saved to a file, and the agent gets a
/// preview with the path.
pub(crate) const DEFAULT_RESULT_LIMIT: usize = 50_000;

/// A tool the model can call. Running calls are cancelled by dropping their future, which
/// is how an interrupt stops them.
pub(crate) trait Tool: Send + Sync {
    fn def(&self) -> ToolDef;

    /// Whether the model sees only its name until it loads it with ToolSearch.
    fn deferred(&self) -> bool {
        false
    }

    /// Words ToolSearch matches besides the name and description; never shown to the model.
    fn search_hint(&self) -> &'static str {
        ""
    }

    /// For a deferred tool: one line on when to load it, shown beside its name.
    fn when_to_use(&self) -> Option<&'static str> {
        None
    }

    /// What a call with this input would touch. Tools that don't say need approval.
    fn access(&self, _input: &Value, _ctx: &ToolContext) -> Access {
        Access::Other {
            needs_approval: true,
            read_only: false,
        }
    }

    /// The longest result kept inline; `None` for tools that limit their own output.
    fn result_limit(&self) -> Option<usize> {
        Some(DEFAULT_RESULT_LIMIT)
    }

    fn run(&self, input: Value, ctx: ToolContext) -> BoxFuture<'_, ToolOutput>;

    /// The result for a call an interrupt stopped.
    fn interrupted(&self, _ctx: &ToolContext) -> ToolOutput {
        ToolOutput::error(INTERRUPTED_TOOL)
    }

    /// Whether a running call is left for the next daemon at a restart, instead of being
    /// waited for.
    fn outlives_restart(&self) -> bool {
        false
    }

    /// Whether a call a restart paused had already started, so it's picked up rather than
    /// checked and run again.
    fn started<'a>(&'a self, _ctx: &'a ToolContext) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }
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
    pub(crate) fn with(tools: Vec<Arc<dyn Tool>>) -> Self {
        Self {
            by_name: tools.into_iter().map(|t| (t.def().name, t)).collect(),
        }
    }

    /// The built-in tools. `files` remembers what each session has read; the task list
    /// lives in `store`.
    pub(crate) fn builtin(
        files: Arc<FileStates>,
        blobs: Blobs,
        commands: Arc<CommandService>,
        store: &Arc<Store>,
        projects: Arc<crate::project_sync::ProjectSync>,
    ) -> Self {
        let mut tools: Vec<Arc<dyn Tool>> = Vec::new();
        let shells = &commands.shells;
        if shells.kind().is_some() {
            tools.push(Arc::new(bash::Bash {
                commands: Arc::clone(&commands),
            }));
        }
        if let Some(powershell) = shells.powershell() {
            tools.push(Arc::new(powershell::PowerShellTool {
                commands: Arc::clone(&commands),
                edition: powershell.exe.edition,
            }));
        }
        if shells.kind().is_some() || shells.powershell().is_some() {
            tools.push(Arc::new(task_stop::TaskStop { commands }));
        }
        tools.extend([
            Arc::new(read::Read {
                files: Arc::clone(&files),
                blobs,
            }),
            Arc::new(write::Write {
                files: Arc::clone(&files),
            }),
            Arc::new(edit::Edit { files }),
            Arc::new(sync::Sync { projects }),
            Arc::new(glob::Glob),
            Arc::new(grep::Grep),
        ] as [Arc<dyn Tool>; 6]);
        tools.extend(tasks::tools(store));
        tools.push(Arc::new(AskUserQuestion));
        let deferred: Vec<search::Entry> = tools
            .iter()
            .filter(|tool| tool.deferred())
            .map(|tool| {
                let def = tool.def();
                search::Entry {
                    name: def.name,
                    description: def.description,
                    hint: tool.search_hint(),
                }
            })
            .collect();
        tools.push(Arc::new(search::ToolSearch { deferred }));

        Self::with(tools)
    }

    /// Every tool's definition, deferred ones marked so.
    pub(crate) fn defs(&self) -> Vec<ToolDef> {
        self.by_name
            .values()
            .map(|tool| ToolDef {
                deferred: tool.deferred(),
                ..tool.def()
            })
            .collect()
    }

    /// The deferred tools' names, each with its line on when to load it.
    pub(crate) fn deferred(&self) -> Vec<(String, Option<&'static str>)> {
        self.by_name
            .iter()
            .filter(|(_, tool)| tool.deferred())
            .map(|(name, tool)| (name.clone(), tool.when_to_use()))
            .collect()
    }

    pub(crate) fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.by_name.get(name).cloned()
    }
}

/// Parses a tool's input, or says what's wrong with it.
fn parse<T: DeserializeOwned>(input: Value) -> Result<T, ToolOutput> {
    serde_json::from_value(input).map_err(|e| ToolOutput::error(format!("Invalid input: {e}")))
}

/// An absolute path from the input, or an error saying it must be absolute.
fn absolute(path: &str) -> Result<PathBuf, ToolOutput> {
    let path = Path::new(path);
    if path.is_absolute() {
        Ok(hame_permissions::paths::normalize(path))
    } else {
        Err(ToolOutput::error(format!(
            "`{}` isn't an absolute path; give the full path.",
            path.display()
        )))
    }
}

/// A path as the permission check should see it: symlinks resolved where the file exists,
/// so a link can't lead somewhere the rules would refuse.
fn resolved(path: &Path) -> PathBuf {
    dunce::canonicalize(path).unwrap_or_else(|_| {
        // A file that doesn't exist yet: resolve its folder.
        match (path.parent(), path.file_name()) {
            (Some(dir), Some(name)) => dunce::canonicalize(dir)
                .map(|dir| dir.join(name))
                .unwrap_or_else(|_| path.to_path_buf()),
            _ => path.to_path_buf(),
        }
    })
}

/// A tool's input path for the permission check: from `key` in the input, resolved, or
/// the working directory when it's missing or relative (the call then fails on its own).
fn input_path(input: &Value, key: &str, ctx: &ToolContext) -> PathBuf {
    match input[key].as_str() {
        Some(path) if Path::new(path).is_absolute() => {
            resolved(&hame_permissions::paths::normalize(Path::new(path)))
        }
        _ => ctx.working_dir.clone(),
    }
}

/// Runs blocking file work off the async threads.
async fn blocking(f: impl FnOnce() -> ToolOutput + Send + 'static) -> ToolOutput {
    tokio::task::spawn_blocking(f)
        .await
        .unwrap_or_else(|e| ToolOutput::error(format!("The tool failed unexpectedly: {e}")))
}

/// A tool definition with a JSON Schema built from `properties` and `required`.
fn def(name: &str, description: &str, properties: Value, required: &[&str]) -> ToolDef {
    ToolDef {
        name: name.to_string(),
        description: description.to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        }),
        deferred: false,
    }
}
