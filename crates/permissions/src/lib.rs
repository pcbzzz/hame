//! Permission decisions for tool calls (docs/architecture/tools.md): rules with Claude
//! Code's syntax, shell commands parsed with the login shell's tree-sitter grammar and
//! checked part by part, read-only commands, protected paths and the session's mode.
//!
//! Pure: no I/O. The daemon resolves paths, gathers rules and grants, and asks a human
//! when the answer is [`Decision::Ask`].

mod commands;
mod decide;
pub mod paths;
mod rules;
pub mod shell;

pub use decide::{Context, Decision, Request, decide};
pub use rules::{Anchors, Rule, RuleSet};
pub use shell::Shell;
