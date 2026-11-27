//! Permission decisions for tool calls (docs/architecture/tools.md): rules with Claude
//! Code's syntax, shell commands parsed with the login shell's tree-sitter grammar and
//! checked part by part, read-only commands, protected paths and the session's mode. No
//! I/O: the daemon gathers rules and grants, and asks a person on [`Decision::Ask`].

mod commands;

pub use commands::{Command, Wrapper};
mod decide;
pub mod paths;
mod rules;
mod shell;

pub use decide::{Context, Decision, Request};
pub use rules::{Anchors, Rule, RuleError, RuleSet};
pub use shell::Shell;
