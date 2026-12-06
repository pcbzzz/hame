//! Permission rules: `Tool` or `Tool(spec)`, with Claude Code's syntax and matching (D76,
//! docs/architecture/tools.md).

use std::path::{Path, PathBuf};

use ignore::gitignore::{Gitignore, GitignoreBuilder};
use regex::Regex;

#[derive(Debug, thiserror::Error)]
pub enum RuleError {
    #[error("`{0}` is missing its closing parenthesis")]
    Unclosed(String),
    #[error("`{0}` doesn't start with a tool name")]
    NoTool(String),
    #[error("`{rule}` has an invalid pattern: {message}")]
    Pattern { rule: String, message: String },
}

/// One parsed rule.
#[derive(Debug, Clone)]
pub struct Rule {
    /// As written, for saying which rule decided.
    pub text: String,
    pub tool: String,
    /// `None` for a bare tool name, which matches every call of the tool.
    spec: Option<Spec>,
}

#[derive(Debug, Clone)]
enum Spec {
    Command(Regex),
    /// A gitignore pattern anchored at the matcher's root.
    Path(Gitignore),
    /// A spec for a tool without spec matching (like `WebFetch(domain:...)`): matches
    /// nothing.
    Other,
}

/// Where relative parts of a rule are anchored.
#[derive(Debug, Clone)]
pub struct Anchors<'a> {
    /// What `/path` means: the root of the config file the rule came from.
    pub root: &'a Path,
    /// What `path` and `./path` mean.
    pub cwd: &'a Path,
    pub home: &'a Path,
}

impl Rule {
    pub fn parse(text: &str, anchors: &Anchors) -> Result<Rule, RuleError> {
        let text = text.trim();
        let (tool, spec) = match text.split_once('(') {
            Some((tool, rest)) => {
                let spec = rest
                    .strip_suffix(')')
                    .ok_or_else(|| RuleError::Unclosed(text.to_string()))?;
                (tool, Some(spec))
            }
            None => (text, None),
        };
        let named = !tool.is_empty()
            && tool
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '*'));
        if !named {
            return Err(RuleError::NoTool(text.to_string()));
        }

        let pattern_error = |message: String| RuleError::Pattern {
            rule: text.to_string(),
            message,
        };
        let spec = match spec {
            None | Some("*" | "") => None,
            Some(spec) => Some(match tool {
                "Bash" => Spec::command(spec, false).map_err(|e| pattern_error(e.to_string()))?,
                // PowerShell compares names without regard to case.
                "PowerShell" => {
                    Spec::command(spec, true).map_err(|e| pattern_error(e.to_string()))?
                }
                "Read" | "Edit" | "Write" => {
                    Spec::path(spec, anchors).map_err(|e| pattern_error(e.to_string()))?
                }
                _ => Spec::Other,
            }),
        };

        Ok(Rule {
            text: text.to_string(),
            tool: tool.to_string(),
            spec,
        })
    }

    /// Whether this rule covers a Bash command (its words joined by spaces).
    pub fn matches_command(&self, command: &str) -> bool {
        self.tool == "Bash" && self.matches_spec(command)
    }

    /// Whether this rule covers a PowerShell command (its words joined by spaces).
    pub fn matches_powershell(&self, command: &str) -> bool {
        self.tool == "PowerShell" && self.matches_spec(command)
    }

    fn matches_spec(&self, command: &str) -> bool {
        match &self.spec {
            None => true,
            Some(Spec::Command(re)) => re.is_match(command),
            Some(Spec::Path(_) | Spec::Other) => false,
        }
    }

    /// Whether this rule covers reading `path` (absolute, normalized).
    pub fn matches_read(&self, path: &Path) -> bool {
        self.tool == "Read" && self.matches_path(path)
    }

    /// Whether this rule covers writing `path`: `Edit` and `Write` rules both cover every
    /// way of writing a file.
    pub fn matches_write(&self, path: &Path) -> bool {
        matches!(self.tool.as_str(), "Edit" | "Write") && self.matches_path(path)
    }

    fn matches_path(&self, path: &Path) -> bool {
        match &self.spec {
            None => true,
            // The matcher panics on paths outside its root.
            Some(Spec::Path(matcher)) => {
                path.starts_with(matcher.path())
                    && matcher.matched_path_or_any_parents(path, false).is_ignore()
            }
            Some(Spec::Command(_) | Spec::Other) => false,
        }
    }

    /// Whether this rule names a tool: exactly, by a trailing `*`, or as a whole MCP server
    /// (`mcp__server`).
    pub fn matches_tool(&self, name: &str) -> bool {
        if self.spec.is_some() {
            return false;
        }

        let rule = self.tool.as_str();
        if rule == name || rule == "*" {
            return true;
        }
        if let Some(prefix) = rule.strip_suffix('*') {
            return name.starts_with(prefix);
        }

        rule.starts_with("mcp__")
            && rule.matches("__").count() == 1
            && name
                .strip_prefix(rule)
                .is_some_and(|rest| rest.starts_with("__"))
    }

    /// Whether this rule may allow `name`: a glob allowing MCP tools must name the server
    /// (`mcp__github__*`), so `*` or `mcp__*` never allows every MCP tool at once.
    pub fn may_allow_tool(&self, name: &str) -> bool {
        match self.tool.strip_suffix('*') {
            Some(prefix) if name.starts_with("mcp__") => prefix.matches("__").count() >= 2,
            _ => true,
        }
    }
}

impl Spec {
    /// `*` matches any text; without one the rule is exact. A trailing ` *` (or legacy
    /// `:*`) also matches the bare command: `ls *` matches `ls` and `ls -la`, not `lsof`.
    fn command(spec: &str, any_case: bool) -> Result<Spec, regex::Error> {
        let spec = match spec.strip_suffix(":*") {
            Some(base) => format!("{base} *"),
            None => spec.to_string(),
        };
        let to_regex = |s: &str| {
            s.split('*')
                .map(regex::escape)
                .collect::<Vec<_>>()
                .join(".*")
        };
        let body = match spec.strip_suffix(" *") {
            Some(base) => format!("{}(?: .*)?", to_regex(base)),
            None => to_regex(&spec),
        };

        let flags = if any_case { "si" } else { "s" };
        Regex::new(&format!("(?{flags})^{body}$")).map(Spec::Command)
    }

    /// A gitignore pattern anchored by its prefix: `//abs` at the filesystem root, `~/x` at
    /// home, `/x` at the config's root, and `x` or `./x` at the working directory.
    fn path(spec: &str, anchors: &Anchors) -> Result<Spec, ignore::Error> {
        let (base, pattern) = if let Some(rest) = spec.strip_prefix("//") {
            (PathBuf::from("/"), format!("/{rest}"))
        } else if let Some(rest) = spec.strip_prefix("~/") {
            (anchors.home.to_path_buf(), format!("/{rest}"))
        } else if spec.starts_with('/') {
            (anchors.root.to_path_buf(), spec.to_string())
        } else {
            let rest = spec.strip_prefix("./").unwrap_or(spec);
            (anchors.cwd.to_path_buf(), rest.to_string())
        };

        let mut builder = GitignoreBuilder::new(base);
        builder.add_line(None, &pattern)?;
        builder.build().map(Spec::Path)
    }
}

/// The rules that apply to one call. Deny is checked first, then ask, then allow; the first
/// match decides.
#[derive(Debug, Clone, Default)]
pub struct RuleSet {
    pub deny: Vec<Rule>,
    pub ask: Vec<Rule>,
    pub allow: Vec<Rule>,
}
