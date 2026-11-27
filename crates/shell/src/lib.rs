//! Reading shell commands with the tree-sitter grammar of the shell that will run them:
//! what the parts are, the commands their wrappers run, and where they redirect. It describes and
//! decides nothing; `harness-permissions` and the daemon build on it
//! (docs/architecture/tools.md).
//!
//! Two views of a command:
//! - **plain**: every part as literal words, only when the whole command is plain commands
//!   joined by `&&`, `||`, `;` and `|`, with literal redirects and literal variable
//!   assignments in front. Anything else (substitutions, expansions, globs, control flow,
//!   backgrounding) runs differently from how it's spelled. This follows Codex's approach.
//! - **all**: the words of every command anywhere in it, however nested, with words that
//!   aren't literal kept as written, so an `rm` inside `$(...)`, a loop or `sh -c '...'` is
//!   still seen.

mod command;
mod options;
mod script;
mod search_path;

pub use command::{Command, Timeout};
pub use search_path::SearchPath;

use std::path::Path;

use tree_sitter::{Node, Parser, Tree};

use crate::script::Script;

/// Longer commands are never plain: too much to show in a prompt or to reason about.
pub const MAX_COMMAND_LEN: usize = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shell {
    Bash,
    Zsh,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redirect {
    pub target: String,
    /// True for `>`, `>>` and friends; false for `<`.
    pub write: bool,
}

/// A command whose every word is literal.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Plain {
    pub commands: Vec<Command>,
    /// Redirect targets, without `/dev/null` and descriptor copies like `2>&1`.
    pub redirects: Vec<Redirect>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parsed {
    /// `None` when the command isn't plain.
    pub plain: Option<Plain>,
    /// The words of every command anywhere in the source, then those of the scripts they
    /// run (`sh -c`, `eval`, `ssh`).
    pub all: Vec<Vec<String>>,
    /// Every redirect target anywhere in the source, as written.
    pub all_redirects: Vec<Redirect>,
}

impl Shell {
    /// The shell for a login shell path like `/bin/zsh`, if we can parse its commands. `sh`
    /// is parsed as bash: the grammars agree on everything plain.
    pub fn from_path(path: &str) -> Option<Shell> {
        match Path::new(path).file_name()?.to_str()? {
            "bash" | "sh" => Some(Shell::Bash),
            "zsh" => Some(Shell::Zsh),
            _ => None,
        }
    }

    /// Reads `src`, finding programs in `path` as the shell running it would.
    pub fn parse(self, src: &str, path: &SearchPath) -> Parsed {
        let tree = self.tree(src);
        let source = Source(src);
        let root = tree.root_node();
        let plain = (src.len() <= MAX_COMMAND_LEN && !root.has_error())
            .then(|| Walk::plain(source, root, path))
            .flatten();

        let mut parsed = Parsed {
            plain,
            all: source.commands(root),
            all_redirects: source.redirects(root),
        };
        parsed.add_scripts(self, path);

        parsed
    }

    fn tree(self, src: &str) -> Tree {
        let language: tree_sitter::Language = match self {
            Shell::Bash => tree_sitter_bash::LANGUAGE.into(),
            Shell::Zsh => tree_sitter_zsh::LANGUAGE.into(),
        };
        let mut parser = Parser::new();
        parser
            .set_language(&language)
            .expect("the grammars are built for this tree-sitter version");

        parser
            .parse(src, None)
            .expect("parsing only stops early with a timeout or cancellation, and none is set")
    }
}

impl Parsed {
    /// Adds the commands and redirects of the scripts its commands run, and of theirs. Each
    /// script is part of the command running it, so this ends.
    fn add_scripts(&mut self, shell: Shell, path: &SearchPath) {
        let mut at = 0;
        while at < self.all.len() {
            let command = Command::read(Vec::new(), self.all[at].clone(), path);
            for script in command.scripts(path) {
                match script {
                    Script::Words(words) => self.all.push(words),
                    Script::Text(text) => {
                        // A script that isn't literal is kept as written; inside its quotes
                        // are still the commands it runs.
                        let text = text
                            .strip_prefix('"')
                            .and_then(|t| t.strip_suffix('"'))
                            .unwrap_or(&text);
                        let tree = shell.tree(text);
                        let source = Source(text);

                        self.all.extend(source.commands(tree.root_node()));
                        self.all_redirects
                            .extend(source.redirects(tree.root_node()));
                    }
                }
            }
            at += 1;
        }
    }
}

/// The text a tree was parsed from.
#[derive(Clone, Copy)]
struct Source<'a>(&'a str);

impl<'a> Source<'a> {
    fn text(self, node: Node) -> &'a str {
        &self.0[node.byte_range()]
    }

    /// A word's value when its spelling is its value: no expansion, escapes or globbing in
    /// any shell we parse for.
    fn literal(self, node: Node) -> Option<String> {
        match node.kind() {
            "word" | "number" => {
                let word = self.text(node);
                let risky = node.named_child_count() > 0
                    || word.starts_with('=')
                    || word.contains([
                        '{', '}', '*', '?', '[', ']', '\\', '~', '^', '#', '$', '`', '!',
                    ]);

                (!risky).then(|| word.to_string())
            }
            "raw_string" => {
                let raw = self.text(node);
                Some(raw.strip_prefix('\'')?.strip_suffix('\'')?.to_string())
            }
            "string" => {
                let mut cursor = node.walk();
                let only_text = node
                    .named_children(&mut cursor)
                    .all(|c| c.kind() == "string_content");
                let inner = self.text(node).strip_prefix('"')?.strip_suffix('"')?;
                // Escape removal still happens inside double quotes.
                let escaped = inner.contains(['\\', '$', '`']);

                (only_text && !escaped).then(|| inner.to_string())
            }
            "concatenation" => {
                let mut out = String::new();
                let mut cursor = node.walk();
                for part in node.named_children(&mut cursor) {
                    out.push_str(&self.literal(part)?);
                }

                (!out.is_empty()).then_some(out)
            }
            _ => None,
        }
    }

    /// A word as rules see it: its literal value, or its spelling when it has none.
    fn word(self, node: Node) -> String {
        self.literal(node)
            .unwrap_or_else(|| self.text(node).to_string())
    }

    /// The words of every `command` node, in source order.
    fn commands(self, root: Node) -> Vec<Vec<String>> {
        let mut found = Vec::new();
        for node in descendants(root).filter(|n| n.kind() == "command") {
            let mut words = Vec::new();
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                match child.kind() {
                    "command_name" => {
                        let name = child.named_child(0).expect("a command name wraps a word");
                        words.push(self.word(name));
                    }
                    "variable_assignment" | "file_redirect" | "herestring_redirect" => {}
                    _ if !words.is_empty() => words.push(self.word(child)),
                    _ => {}
                }
            }
            if !words.is_empty() {
                found.push(words);
            }
        }

        found
    }

    /// Every file redirect's target, in source order.
    fn redirects(self, root: Node) -> Vec<Redirect> {
        let mut found = Vec::new();
        for node in descendants(root).filter(|n| n.kind() == "file_redirect") {
            let mut write = true;
            let mut target = None;
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                match child.kind() {
                    "<" | "<&" => write = false,
                    "file_descriptor" => {}
                    _ if child.is_named() => target = Some(child),
                    _ => {}
                }
            }
            if let Some(target) = target.filter(|t| t.kind() != "number") {
                found.push(Redirect {
                    target: self.word(target),
                    write,
                });
            }
        }

        found
    }
}

/// `root` and every node below it, in source order.
fn descendants(root: Node) -> impl Iterator<Item = Node> {
    let mut stack = vec![root];
    std::iter::from_fn(move || {
        let node = stack.pop()?;
        let mut cursor = node.walk();
        let children: Vec<Node> = node.named_children(&mut cursor).collect();
        stack.extend(children.into_iter().rev());
        Some(node)
    })
}

/// Walks a tree that may be plain, collecting its parts and redirects.
struct Walk<'a> {
    source: Source<'a>,
    path: &'a SearchPath,
    plain: Plain,
}

impl<'a> Walk<'a> {
    fn plain(source: Source<'a>, root: Node, path: &'a SearchPath) -> Option<Plain> {
        let mut walk = Walk {
            source,
            path,
            plain: Plain::default(),
        };
        walk.statements(root)?;

        (!walk.plain.commands.is_empty()).then_some(walk.plain)
    }

    /// `program` and `list`: statements joined by `;`, `&&`, `||` or newlines.
    fn statements(&mut self, node: Node) -> Option<()> {
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            match (child.is_named(), child.kind()) {
                (true, "comment") => {}
                (true, _) => self.statement(child)?,
                (false, ";" | "&&" | "||" | "\n") => {}
                // `&` (background), `;;` and anything else.
                (false, _) => return None,
            }
        }

        Some(())
    }

    fn statement(&mut self, node: Node) -> Option<()> {
        match node.kind() {
            "list" => self.statements(node),
            "pipeline" => {
                let mut cursor = node.walk();
                for child in node.children(&mut cursor) {
                    match (child.is_named(), child.kind()) {
                        (true, _) => self.statement(child)?,
                        (false, "|") => {}
                        (false, _) => return None,
                    }
                }

                Some(())
            }
            "redirected_statement" => {
                let mut body = None;
                let mut redirects = Vec::new();
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    match child.kind() {
                        "file_redirect" => redirects.push(child),
                        _ if body.is_none() => body = Some(child),
                        _ => return None,
                    }
                }
                // tree-sitter attaches a trailing redirect to a whole `a && b` list rather
                // than its last command; only the targets matter here.
                self.statement(body?)?;
                for redirect in redirects {
                    self.redirect(redirect)?;
                }

                Some(())
            }
            "command" => self.command(node),
            _ => None,
        }
    }

    fn command(&mut self, node: Node) -> Option<()> {
        let mut env = Vec::new();
        let mut words = Vec::new();
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if !child.is_named() {
                return None;
            }
            match child.kind() {
                "variable_assignment" if words.is_empty() => env.push(self.assignment(child)?),
                "command_name" => words.push(self.source.literal(child.named_child(0)?)?),
                "file_redirect" => self.redirect(child)?,
                _ if !words.is_empty() => words.push(self.source.literal(child)?),
                _ => return None,
            }
        }
        if words.is_empty() {
            return None;
        }

        self.plain
            .commands
            .push(Command::read(env, words, self.path));
        Some(())
    }

    fn assignment(&self, node: Node) -> Option<(String, String)> {
        let mut name = None;
        let mut value = String::new();
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            match child.kind() {
                "variable_name" => name = Some(self.source.text(child).to_string()),
                "=" => {}
                _ => value = self.source.literal(child)?,
            }
        }

        Some((name?, value))
    }

    fn redirect(&mut self, node: Node) -> Option<()> {
        let mut operator = None;
        let mut target = None;
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            match child.kind() {
                "file_descriptor" => {}
                kind if !child.is_named() => operator = Some(kind),
                _ => target = Some(child),
            }
        }
        let (operator, target) = (operator?, target?);

        // Copying a descriptor (`2>&1`, `>&2`) touches no file.
        if matches!(operator, ">&" | "<&") && target.kind() == "number" {
            return Some(());
        }
        let write = match operator {
            ">" | ">>" | ">|" | "&>" | "&>>" | ">&" => true,
            "<" => false,
            _ => return None,
        };
        let target = self.source.literal(target)?;
        if target != "/dev/null" {
            self.plain.redirects.push(Redirect { target, write });
        }

        Some(())
    }
}
