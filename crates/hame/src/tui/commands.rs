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
