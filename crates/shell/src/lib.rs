//! Reading shell commands with the tree-sitter grammar of the shell that will run them:
//! what the parts are, the commands their wrappers run, and where they redirect. It describes and
//! decides nothing; `hame-permissions` and the daemon build on it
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
pub mod powershell;
mod script;
mod search_path;

pub use command::{Command, Timeout};
pub use search_path::SearchPath;

use std::iter::Peekable;
use std::path::Path;
use std::str::Chars;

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
    /// The shell for a path like `/bin/zsh`: bash or zsh, the shells we can parse. `sh` isn't
    /// bash: it's often dash, which lacks what bash commands use.
    pub fn from_path(path: &str) -> Option<Shell> {
        match Path::new(path).file_name()?.to_str()? {
            "bash" => Some(Shell::Bash),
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
            all: Vec::new(),
            all_redirects: Vec::new(),
        };
        parsed.add_source(self, source, root, path);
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
                    Script::Text(text) => self.add_text(shell, &text, path),
                }
            }
            at += 1;
        }
    }

    /// Adds the commands and redirects of a script's text. One that isn't literal is kept as
    /// written; inside its quotes are still the commands it runs.
    fn add_text(&mut self, shell: Shell, text: &str, path: &SearchPath) {
        let text = text
            .strip_prefix('"')
            .and_then(|t| t.strip_suffix('"'))
            .unwrap_or(text);
        let tree = shell.tree(text);

        self.add_source(shell, Source(text), tree.root_node(), path);
    }

    /// Adds a tree's commands and redirects, and those of the here-documents its shells read
    /// as their script.
    fn add_source(&mut self, shell: Shell, source: Source, root: Node, path: &SearchPath) {
        self.all.extend(source.commands(root));
        self.all_redirects.extend(source.redirects(root));
        for script in source.stdin_scripts(root, path) {
            self.add_text(shell, &script, path);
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
        self.value(node, false)
    }

    /// A word as rules see it: its value, with `$'...'` decoded, or its spelling when it has
    /// none.
    fn word(self, node: Node) -> String {
        self.value(node, true)
            .unwrap_or_else(|| self.text(node).to_string())
    }

    /// A word's value; `$'...'` strings only with `ansi_c`, as they hold escapes.
    fn value(self, node: Node, ansi_c: bool) -> Option<String> {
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
                    out.push_str(&self.value(part, ansi_c)?);
                }

                (!out.is_empty()).then_some(out)
            }
            "ansi_c_string" if ansi_c => {
                let inner = self.text(node).strip_prefix("$'")?.strip_suffix('\'')?;
                Some(Self::ansi_c(inner))
            }
            _ => None,
        }
    }

    /// The inside of a `$'...'` string with bash's backslash escapes decoded.
    fn ansi_c(inner: &str) -> String {
        fn digits(chars: &mut Peekable<Chars>, radix: u32, max: usize) -> Option<u32> {
            let mut text = String::new();
            while text.len() < max
                && let Some(c) = chars.next_if(|c| c.is_digit(radix))
            {
                text.push(c);
            }

            u32::from_str_radix(&text, radix).ok()
        }

        // Octal and `\x` escapes give bytes, which the shell's locale reads as UTF-8.
        let mut bytes: Vec<u8> = Vec::new();
        let text = |bytes: &mut Vec<u8>, part: &str| bytes.extend_from_slice(part.as_bytes());
        let mut chars = inner.chars().peekable();
        while let Some(c) = chars.next() {
            if c != '\\' {
                text(&mut bytes, c.encode_utf8(&mut [0; 4]));
                continue;
            }
            let Some(escape) = chars.next() else {
                text(&mut bytes, "\\");
                break;
            };
            match escape {
                'a' => bytes.push(0x07),
                'b' => bytes.push(0x08),
                'e' | 'E' => bytes.push(0x1b),
                'f' => bytes.push(0x0c),
                'n' => bytes.push(b'\n'),
                'r' => bytes.push(b'\r'),
                't' => bytes.push(b'\t'),
                'v' => bytes.push(0x0b),
                '\\' | '\'' | '"' | '?' => text(&mut bytes, escape.encode_utf8(&mut [0; 4])),
                // Up to three octal digits, this one included; the byte's low 8 bits.
                '0'..='7' => {
                    let mut value = escape.to_digit(8).expect("an octal digit");
                    for _ in 0..2 {
                        let Some(digit) = chars.next_if(|c| c.is_digit(8)) else {
                            break;
                        };
                        value = value * 8 + digit.to_digit(8).expect("an octal digit");
                    }
                    bytes.push(value as u8);
                }
                'x' => match digits(&mut chars, 16, 2) {
                    Some(value) => bytes.push(value as u8),
                    None => text(&mut bytes, "\\x"),
                },
                'u' | 'U' => {
                    let max = if escape == 'u' { 4 } else { 8 };
                    match digits(&mut chars, 16, max).and_then(char::from_u32) {
                        Some(decoded) => text(&mut bytes, decoded.encode_utf8(&mut [0; 4])),
                        None => {
                            text(&mut bytes, "\\");
                            text(&mut bytes, escape.encode_utf8(&mut [0; 4]));
                        }
                    }
                }
                'c' => match chars.next() {
                    Some(control) => bytes.push((control as u8) & 0x1f),
                    None => text(&mut bytes, "\\c"),
                },
                other => {
                    text(&mut bytes, "\\");
                    text(&mut bytes, other.encode_utf8(&mut [0; 4]));
                }
            }
        }

        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// The words of every command, in source order. zsh's `coproc` is read by the grammar
    /// as bash's `coproc NAME cmd`, so its "name" is the command's.
    fn commands(self, root: Node) -> Vec<Vec<String>> {
        let mut found = Vec::new();
        for node in descendants(root) {
            let words = match node.kind() {
                "command" => self.command_words(node),
                // In bash's `coproc NAME { ... }` the name is only a name.
                "coprocess_statement" => {
                    let Some(name) = node.child_by_field_name("name") else {
                        continue;
                    };
                    let mut words = vec![self.word(name)];
                    match node.child_by_field_name("command") {
                        None => {}
                        Some(command) if command.kind() == "command" => {
                            words.extend(self.command_words(command));
                        }
                        Some(_) => continue,
                    }

                    words
                }
                _ => continue,
            };
            if !words.is_empty() {
                found.push(words);
            }
        }

        found
    }

    /// A command node's words, with those tree-sitter files under a redirect after it.
    fn command_words(self, node: Node) -> Vec<String> {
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
            for redirect in Self::redirects_of(node) {
                words.extend(Self::redirect_words(redirect).map(|w| self.word(w)));
            }
        }

        words
    }

    /// The redirects that apply to a command node: its own, and those of a redirected
    /// statement it ends. tree-sitter hangs `a && b > f` on the whole list, but the shell
    /// applies it to `b`.
    fn redirects_of(command: Node) -> Vec<Node> {
        let is_redirect = |n: &Node| n.kind().ends_with("_redirect");
        let mut cursor = command.walk();
        let mut found: Vec<Node> = command
            .named_children(&mut cursor)
            .filter(is_redirect)
            .collect();

        let mut node = command;
        while let Some(parent) = node.parent() {
            let mut cursor = parent.walk();
            match parent.kind() {
                "list" | "pipeline" if parent.named_children(&mut cursor).last() == Some(node) => {
                    node = parent;
                }
                "redirected_statement" if parent.child_by_field_name("body") == Some(node) => {
                    found.extend(parent.named_children(&mut cursor).filter(is_redirect));
                    break;
                }
                _ => break,
            }
        }

        found
    }

    /// A redirect's file: its first destination.
    fn redirect_target(redirect: Node) -> Option<Node> {
        redirect.child_by_field_name("destination")
    }

    /// The words tree-sitter files under a redirect that the shell passes to the command:
    /// destinations after the first (`rm > f -rf x`) and words after a here-document's start
    /// (`sh <<EOF -s`).
    fn redirect_words(redirect: Node) -> impl Iterator<Item = Node> {
        let mut cursor = redirect.walk();
        let destinations: Vec<Node> = redirect
            .children_by_field_name("destination", &mut cursor)
            .skip(1)
            .collect();
        let arguments: Vec<Node> = redirect
            .children_by_field_name("argument", &mut cursor)
            .collect();

        destinations.into_iter().chain(arguments)
    }

    /// Every file redirect's target, in source order.
    fn redirects(self, root: Node) -> Vec<Redirect> {
        let mut found = Vec::new();
        for node in descendants(root).filter(|n| n.kind() == "file_redirect") {
            let mut cursor = node.walk();
            let write = !node
                .children(&mut cursor)
                .any(|c| matches!(c.kind(), "<" | "<&"));
            if let Some(target) = Self::redirect_target(node).filter(|t| t.kind() != "number") {
                found.push(Redirect {
                    target: self.word(target),
                    write,
                });
            }
        }

        found
    }

    /// The here-documents a shell reads as its script (`sh <<EOF`): a shell given one with no
    /// script of its own.
    fn stdin_scripts(self, root: Node, path: &SearchPath) -> Vec<String> {
        let mut found = Vec::new();
        for node in descendants(root).filter(|n| n.kind() == "command") {
            let words = self.command_words(node);
            if words.is_empty() {
                continue;
            }
            let command = Command::read(Vec::new(), words, path);
            if !command.is_shell() || !command.scripts(path).is_empty() {
                continue;
            }
            for redirect in Self::redirects_of(node) {
                let mut cursor = redirect.walk();
                let body = redirect
                    .named_children(&mut cursor)
                    .find(|c| c.kind() == "heredoc_body");
                found.extend(body.map(|b| self.text(b).to_string()));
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
    /// Read into commands once the walk is done: a redirect after a part can still add words
    /// to it.
    parts: Vec<Part>,
    redirects: Vec<Redirect>,
}

/// One plain command's assignments and words, before they're read.
struct Part {
    env: Vec<(String, String)>,
    words: Vec<String>,
}

impl<'a> Walk<'a> {
    fn plain(source: Source<'a>, root: Node, path: &SearchPath) -> Option<Plain> {
        let mut walk = Walk {
            source,
            parts: Vec::new(),
            redirects: Vec::new(),
        };
        walk.statements(root)?;
        if walk.parts.is_empty() {
            return None;
        }

        Some(Plain {
            commands: walk
                .parts
                .into_iter()
                .map(|part| Command::read(part.env, part.words, path))
                .collect(),
            redirects: walk.redirects,
        })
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
                // than its last command, which is the one it applies to.
                self.statement(body?)?;
                for redirect in redirects {
                    let words = self.redirect(redirect)?;
                    self.parts.last_mut()?.words.extend(words);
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
                "file_redirect" => {
                    let extra = self.redirect(child)?;
                    words.extend(extra);
                }
                _ if !words.is_empty() => words.push(self.source.literal(child)?),
                _ => return None,
            }
        }
        if words.is_empty() {
            return None;
        }

        self.parts.push(Part { env, words });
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

    /// Records a redirect's target and returns the words after it, which the shell passes
    /// to the command.
    fn redirect(&mut self, node: Node) -> Option<Vec<String>> {
        let mut cursor = node.walk();
        let operator = node.children(&mut cursor).find(|c| !c.is_named())?.kind();
        let target = Source::redirect_target(node)?;
        let words = Source::redirect_words(node)
            .map(|word| self.source.literal(word))
            .collect::<Option<Vec<String>>>()?;

        // Copying a descriptor (`2>&1`, `>&2`) touches no file.
        if matches!(operator, ">&" | "<&") && target.kind() == "number" {
            return Some(words);
        }
        let write = match operator {
            ">" | ">>" | ">|" | "&>" | "&>>" | ">&" => true,
            "<" => false,
            _ => return None,
        };
        let target = self.source.literal(target)?;
        if target != "/dev/null" {
            self.redirects.push(Redirect { target, write });
        }

        Some(words)
    }
}
