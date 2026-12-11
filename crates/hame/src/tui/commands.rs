//! The slash commands: one registry that the `/` menu, `/help` and the composer read.

use super::action::Action;

pub struct Command {
    pub name: &'static str,
    pub description: &'static str,
    /// What follows the name, for help, e.g. `<dir>`.
    pub args: Option<&'static str>,
    /// The action it runs, given what was typed after the name.
    pub action: fn(&str) -> Action,
}

pub const COMMANDS: &[Command] = &[
    Command {
        name: "new",
        description: "Start a new session in this folder",
        args: None,
        action: |_| Action::NewDraft,
    },
    Command {
        name: "resume",
        description: "Open an earlier session",
        args: None,
        action: |_| Action::ListSessions,
    },
    Command {
        name: "model",
        description: "Pick the session's model and reasoning level",
        args: Some("[provider/model]"),
        action: |args| Action::PickModel(args.into()),
    },
    Command {
        name: "mode",
        description: "Set the permission mode",
        args: Some("[mode]"),
        action: |args| Action::PickMode(args.into()),
    },
    Command {
        name: "tasks",
        description: "Show every task, or just the current one",
        args: None,
        action: |_| Action::ExpandTasks,
    },
    Command {
        name: "approve",
        description: "Run the call auto mode last blocked",
        args: None,
        action: |_| Action::Approve,
    },
    Command {
        name: "rename",
        description: "Rename the session",
        args: Some("[title]"),
        action: |args| Action::Rename(args.into()),
    },
    Command {
        name: "compact",
        description: "Summarize the conversation so far to free up context",
        args: None,
        action: |_| Action::Compact,
    },
    Command {
        name: "archive",
        description: "Archive the session and start a new one",
        args: None,
        action: |_| Action::Archive,
    },
    Command {
        name: "trust",
        description: "Trust this folder as a project",
        args: None,
        action: |_| Action::Trust,
    },
    Command {
        name: "login",
        description: "Add a provider",
        args: None,
        action: |_| Action::Login,
    },
    Command {
        name: "logout",
        description: "Remove a provider and its key",
        args: None,
        action: |_| Action::Logout,
    },
    Command {
        name: "devices",
        description: "Your devices, or start a network from this machine",
        args: None,
        action: |_| Action::Devices,
    },
    Command {
        name: "status",
        description: "Daemon, session, model, mode and context",
        args: None,
        action: |_| Action::Status,
    },
    Command {
        name: "cd",
        description: "Move the session's current folder",
        args: Some("<folder>"),
        action: |args| Action::Cd(args.into()),
    },
    Command {
        name: "export",
        description: "Write the transcript to a file",
        args: Some("[file]"),
        action: |args| Action::Export(args.into()),
    },
    Command {
        name: "raw",
        description: "Hand the mouse to the terminal for selecting, or take it back",
        args: None,
        action: |_| Action::Raw,
    },
    Command {
        name: "help",
        description: "Keys and commands",
        args: None,
        action: |_| Action::Help,
    },
    Command {
        name: "exit",
        description: "Quit",
        args: None,
        action: |_| Action::Quit,
    },
];

impl Command {
    /// The action a line typed in the composer runs, if it names a command.
    pub fn parse(line: &str) -> Option<Action> {
        let rest = line.trim().strip_prefix('/')?;
        let (name, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        let command = COMMANDS.iter().find(|c| c.name == name)?;

        Some((command.action)(args.trim()))
    }
}
