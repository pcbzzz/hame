//! Deciding one call (docs/architecture/tools.md, "Order of checks"): built-in
//! protections, then deny rules, ask rules, protected paths, allow rules, and finally the
//! session's mode.

use std::path::{Path, PathBuf};

use harness_proto::config::PermissionMode;

use crate::commands::Command;
use crate::paths;
use crate::rules::RuleSet;
use crate::shell::Shell;

/// Approval offers at most this many rules for one command.
const MAX_SUGGESTIONS: usize = 5;

/// What a tool call wants to do.
#[derive(Debug, Clone, Copy)]
pub enum Request<'a> {
    Command(&'a str),
    /// Read a file (absolute, normalized).
    Read(&'a Path),
    /// Create, change or delete a file (absolute, normalized).
    Write(&'a Path),
    /// Any other tool, by name.
    Tool {
        name: &'a str,
        /// False for tools that never need approval (the task list, ToolSearch).
        needs_approval: bool,
        /// Whether it only reads (allowed in read-only mode).
        read_only: bool,
    },
}

/// Where and how a call happens.
#[derive(Debug, Clone)]
pub struct Context<'a> {
    pub mode: PermissionMode,
    pub rules: &'a RuleSet,
    /// The shell commands run in; `None` for one we can't parse.
    pub shell: Option<Shell>,

    pub cwd: &'a Path,
    pub home: &'a Path,
    /// The folders the agent works in (the project and any added folders): reads inside
    /// run, and Accept-edits writes inside run.
    pub roots: &'a [PathBuf],
    /// Harness's own data: never read or written, whatever the rules or mode.
    pub forbidden: &'a [PathBuf],
    /// The session's own folders: read and written without asking, even inside
    /// `forbidden`.
    pub session_dirs: &'a [PathBuf],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// A person decides. `suggestions` are rules they can add so it isn't asked again.
    Ask {
        reason: String,
        suggestions: Vec<String>,
    },
    Deny {
        reason: String,
    },
}

impl Decision {
    fn deny(reason: impl Into<String>) -> Decision {
        Decision::Deny {
            reason: reason.into(),
        }
    }

    fn ask(reason: impl Into<String>, suggestions: Vec<String>) -> Decision {
        Decision::Ask {
            reason: reason.into(),
            suggestions,
        }
    }
}

impl Context<'_> {
    pub fn decide(&self, request: Request) -> Decision {
        match request {
            Request::Read(path) => self.read(path),
            Request::Write(path) => self.write(path),
            Request::Command(command) => self.run(command),
            Request::Tool {
                name,
                needs_approval,
                read_only,
            } => self.tool(name, needs_approval, read_only),
        }
    }

    fn read(&self, path: &Path) -> Decision {
        let rules = self.rules;
        if self.forbidden(path) {
            return Decision::deny(format!(
                "{} belongs to harness itself; agents can't read it",
                path.display()
            ));
        }
        if let Some(rule) = rules.deny.iter().find(|r| r.matches_read(path)) {
            return Decision::deny(format!(
                "reading {} is denied by `{}`",
                path.display(),
                rule.text
            ));
        }
        if let Some(rule) = rules.ask.iter().find(|r| r.matches_read(path)) {
            return Decision::ask(
                format!("`{}` asks before reading this", rule.text),
                Vec::new(),
            );
        }

        let allowed = rules.allow.iter().any(|r| r.matches_read(path))
            || self.in_project(path)
            || self.in_session(path)
            || self.mode == PermissionMode::AllowAll;
        if allowed {
            return Decision::Allow;
        }

        Decision::ask(
            format!("{} is outside the project", path.display()),
            vec![format!(
                "Read(/{}/**)",
                path.parent().unwrap_or(path).display()
            )],
        )
    }

    fn write(&self, path: &Path) -> Decision {
        let rules = self.rules;
        if self.forbidden(path) {
            return Decision::deny(format!(
                "{} belongs to harness itself; agents can't change it",
                path.display()
            ));
        }
        // A `Read` deny also blocks writing.
        if let Some(rule) = rules
            .deny
            .iter()
            .find(|r| r.matches_write(path) || r.matches_read(path))
        {
            return Decision::deny(format!(
                "writing {} is denied by `{}`",
                path.display(),
                rule.text
            ));
        }
        if let Some(rule) = rules.ask.iter().find(|r| r.matches_write(path)) {
            return Decision::ask(
                format!("`{}` asks before changing this", rule.text),
                Vec::new(),
            );
        }

        if self.in_session(path) {
            return Decision::Allow;
        }
        match self.mode {
            PermissionMode::AllowAll => return Decision::Allow,
            PermissionMode::ReadOnly => return Decision::deny("the session is in read-only mode"),
            PermissionMode::Ask | PermissionMode::AcceptEdits | PermissionMode::Auto => {}
        }
        if paths::protected(path) {
            return Decision::ask(
                format!("{} configures tools or runs code", path.display()),
                Vec::new(),
            );
        }
        if rules.allow.iter().any(|r| r.matches_write(path)) {
            return Decision::Allow;
        }

        let in_project = self.in_project(path);
        if in_project && self.mode == PermissionMode::AcceptEdits {
            return Decision::Allow;
        }
        let reason = if in_project {
            format!("change {}", path.display())
        } else {
            format!("{} is outside the project", path.display())
        };

        Decision::ask(
            reason,
            vec![format!(
                "Edit(/{}/**)",
                path.parent().unwrap_or(path).display()
            )],
        )
    }

    fn run(&self, command: &str) -> Decision {
        let Some(shell) = self.shell else {
            return match self.mode {
                PermissionMode::AllowAll => Decision::Allow,
                PermissionMode::ReadOnly => Decision::deny("the session is in read-only mode"),
                PermissionMode::Ask | PermissionMode::AcceptEdits | PermissionMode::Auto => {
                    Decision::ask(
                        "commands for this shell can't be checked before they run",
                        Vec::new(),
                    )
                }
            };
        };
        let parsed = shell.parse(command);

        // Deny and ask rules match any command anywhere in it, however nested.
        let mut asked_by = None;
        for form in parsed.all.iter().flat_map(|words| Command::forms(words)) {
            if let Some(rule) = self.rules.deny.iter().find(|r| r.matches_command(&form)) {
                return Decision::deny(format!("`{form}` is denied by `{}`", rule.text));
            }
            if asked_by.is_none()
                && let Some(rule) = self.rules.ask.iter().find(|r| r.matches_command(&form))
            {
                asked_by = Some(format!("`{}` asks before running `{form}`", rule.text));
            }
        }
        for redirect in &parsed.all_redirects {
            let target = self.resolve(&redirect.target);
            if self.forbidden(&target) {
                return Decision::deny(format!("{} belongs to harness itself", target.display()));
            }
        }
        if let Some(reason) = asked_by {
            return Decision::ask(reason, Vec::new());
        }
        if self.mode == PermissionMode::AllowAll {
            return Decision::Allow;
        }

        let Some(plain) = &parsed.plain else {
            return match self.mode {
                PermissionMode::ReadOnly => Decision::deny("the session is in read-only mode"),
                _ => Decision::ask(
                    "this command has parts that can't be checked before it runs",
                    Vec::new(),
                ),
            };
        };

        let mut unapproved: Vec<Command> = Vec::new();
        let mut unvouched: Vec<String> = Vec::new();
        let mut read_only = true;
        for part in &plain.parts {
            let Some(command) = part.command() else {
                read_only = false;
                unvouched.push(part.words.join(" "));
                continue;
            };
            let only_reads = command.is_read_only() && self.reads_stay_inside(&command);
            let allowed = only_reads
                || self
                    .rules
                    .allow
                    .iter()
                    .any(|r| r.matches_command(&command.text()))
                || (self.mode == PermissionMode::AcceptEdits && self.may_edit(&command));
            read_only &= only_reads;
            if !allowed {
                unapproved.push(command);
            }
        }

        // Redirects are file access: writes like Write, reads like Read.
        let mut redirect_reason = None;
        for redirect in &plain.redirects {
            let target = self.resolve(&redirect.target);
            let decision = if redirect.write {
                read_only = false;
                self.write(&target)
            } else {
                self.read(&target)
            };
            match decision {
                Decision::Allow => {}
                Decision::Deny { reason } => return Decision::deny(reason),
                Decision::Ask { reason, .. } => redirect_reason = redirect_reason.or(Some(reason)),
            }
        }

        if self.mode == PermissionMode::ReadOnly {
            return if read_only {
                Decision::Allow
            } else {
                Decision::deny("the session is in read-only mode")
            };
        }
        if unapproved.is_empty() && unvouched.is_empty() && redirect_reason.is_none() {
            return Decision::Allow;
        }

        let mut suggestions: Vec<String> = unapproved
            .iter()
            .map(|c| format!("Bash({})", c.suggested_rule()))
            .collect();
        suggestions.dedup();
        suggestions.truncate(MAX_SUGGESTIONS);
        let pending: Vec<String> = unapproved
            .iter()
            .map(Command::text)
            .chain(unvouched)
            .collect();
        let reason = redirect_reason.unwrap_or_else(|| match pending.as_slice() {
            [one] => format!("run `{one}`"),
            _ => format!("run {} commands", pending.len()),
        });

        Decision::ask(reason, suggestions)
    }

    fn tool(&self, name: &str, needs_approval: bool, read_only: bool) -> Decision {
        let rules = self.rules;
        if let Some(rule) = rules.deny.iter().find(|r| r.matches_tool(name)) {
            return Decision::deny(format!("{name} is denied by `{}`", rule.text));
        }
        if let Some(rule) = rules.ask.iter().find(|r| r.matches_tool(name)) {
            return Decision::ask(
                format!("`{}` asks before using {name}", rule.text),
                Vec::new(),
            );
        }
        if !needs_approval {
            return Decision::Allow;
        }

        match self.mode {
            PermissionMode::AllowAll => return Decision::Allow,
            PermissionMode::ReadOnly if read_only => return Decision::Allow,
            PermissionMode::ReadOnly => return Decision::deny("the session is in read-only mode"),
            PermissionMode::Ask | PermissionMode::AcceptEdits | PermissionMode::Auto => {}
        }
        if rules
            .allow
            .iter()
            .any(|r| r.matches_tool(name) && r.may_allow_tool(name))
        {
            return Decision::Allow;
        }

        Decision::ask(format!("use {name}"), vec![name.to_string()])
    }

    /// Read-only commands still ask when an argument is a path leading out of the project
    /// (absolute, `~` or `..`), and `cd` asks when it leaves it.
    fn reads_stay_inside(&self, command: &Command) -> bool {
        let words = command.words();
        let paths_inside = words[1..].iter().all(|arg| {
            let looks_like_path =
                arg.starts_with('/') || arg.starts_with('~') || arg.contains("..");
            if !looks_like_path {
                return true;
            }

            let path = self.resolve(arg);
            self.in_project(&path) || self.in_session(&path)
        });
        // `cd` alone goes home.
        let cd_inside = words[0] != "cd"
            || words
                .get(1)
                .is_some_and(|dir| self.in_project(&self.resolve(dir)));

        paths_inside && cd_inside
    }

    /// Accept-edits commands are allowed on paths inside the project, none protected, and
    /// never removing a project folder itself.
    fn may_edit(&self, command: &Command) -> bool {
        let Some(targets) = command.edit_targets() else {
            return false;
        };
        let removing = matches!(command.words()[0].as_str(), "rm" | "rmdir");

        !targets.is_empty()
            && targets.iter().all(|target| {
                if target.contains(['*', '?', '[', '~']) {
                    return false;
                }

                let path = self.resolve(target);
                self.in_project(&path)
                    && !paths::protected(&path)
                    && !self.forbidden(&path)
                    && !(removing && self.roots.iter().any(|root| root.starts_with(&path)))
            })
    }

    /// `path` made absolute against the working directory (`~` against home).
    fn resolve(&self, path: &str) -> PathBuf {
        paths::resolve(path, self.cwd, self.home)
    }

    fn in_project(&self, path: &Path) -> bool {
        self.roots.iter().any(|root| path.starts_with(root))
    }

    fn in_session(&self, path: &Path) -> bool {
        self.session_dirs.iter().any(|dir| path.starts_with(dir))
    }

    fn forbidden(&self, path: &Path) -> bool {
        self.forbidden.iter().any(|dir| path.starts_with(dir)) && !self.in_session(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::{Anchors, Rule};

    struct Setup {
        rules: RuleSet,
        roots: Vec<PathBuf>,
        forbidden: Vec<PathBuf>,
        session: Vec<PathBuf>,
    }

    fn setup(allow: &[&str], ask: &[&str], deny: &[&str]) -> Setup {
        let anchors = Anchors {
            root: Path::new("/w/app"),
            cwd: Path::new("/w/app"),
            home: Path::new("/home/me"),
        };
        let parse = |list: &[&str]| -> Vec<Rule> {
            list.iter()
                .map(|r| Rule::parse(r, &anchors).unwrap())
                .collect()
        };
        Setup {
            rules: RuleSet {
                allow: parse(allow),
                ask: parse(ask),
                deny: parse(deny),
            },
            roots: vec![PathBuf::from("/w/app")],
            forbidden: vec![PathBuf::from("/home/me/.local/share/harness")],
            session: vec![PathBuf::from("/home/me/.local/share/harness/sessions/s1")],
        }
    }

    impl Setup {
        fn ctx(&self, mode: PermissionMode) -> Context<'_> {
            Context {
                mode,
                cwd: Path::new("/w/app"),
                roots: &self.roots,
                home: Path::new("/home/me"),
                shell: Some(Shell::Zsh),
                rules: &self.rules,
                forbidden: &self.forbidden,
                session_dirs: &self.session,
            }
        }
        fn cmd(&self, mode: PermissionMode, command: &str) -> Decision {
            self.ctx(mode).decide(Request::Command(command))
        }
    }

    use PermissionMode::*;

    fn is_ask(d: &Decision) -> bool {
        matches!(d, Decision::Ask { .. })
    }
    fn is_deny(d: &Decision) -> bool {
        matches!(d, Decision::Deny { .. })
    }

    #[test]
    fn reads() {
        let s = setup(&["Read(//etc/hosts)"], &[], &["Read(.env)"]);
        let read = |mode, p: &str| s.ctx(mode).decide(Request::Read(Path::new(p)));
        assert_eq!(read(Ask, "/w/app/src/main.rs"), Decision::Allow);
        assert!(is_ask(&read(Ask, "/etc/passwd")));
        assert_eq!(read(Ask, "/etc/hosts"), Decision::Allow);
        assert!(is_deny(&read(AllowAll, "/w/app/.env")));
        assert_eq!(read(AllowAll, "/etc/passwd"), Decision::Allow);
        // Harness's own data, except the session's folder.
        assert!(is_deny(&read(
            AllowAll,
            "/home/me/.local/share/harness/harness.db"
        )));
        assert_eq!(
            read(Ask, "/home/me/.local/share/harness/sessions/s1/result.txt"),
            Decision::Allow
        );
    }

    #[test]
    fn writes_by_mode() {
        let s = setup(&["Edit(/docs/**)"], &[], &[]);
        let write = |mode, p: &str| s.ctx(mode).decide(Request::Write(Path::new(p)));
        assert!(is_ask(&write(Ask, "/w/app/src/main.rs")));
        assert_eq!(write(Ask, "/w/app/docs/x.md"), Decision::Allow);
        assert_eq!(write(AcceptEdits, "/w/app/src/main.rs"), Decision::Allow);
        assert!(is_ask(&write(AcceptEdits, "/tmp/elsewhere")));
        assert!(is_deny(&write(ReadOnly, "/w/app/src/main.rs")));
        assert_eq!(write(AllowAll, "/tmp/elsewhere"), Decision::Allow);
        // Protected paths ask even in Accept-edits; Allow all writes them.
        assert!(is_ask(&write(AcceptEdits, "/w/app/.git/hooks/pre-commit")));
        assert!(is_ask(&write(AcceptEdits, "/w/app/.harness/config.toml")));
        assert_eq!(write(AllowAll, "/w/app/.git/config"), Decision::Allow);
        // The scratchpad never asks.
        assert_eq!(
            write(Ask, "/home/me/.local/share/harness/sessions/s1/scratch.txt"),
            Decision::Allow
        );
        assert!(is_deny(&write(
            AllowAll,
            "/home/me/.local/share/harness/config"
        )));
    }

    #[test]
    fn commands_in_ask_mode() {
        let s = setup(
            &["Bash(cargo test *)"],
            &["Bash(git push *)"],
            &["Bash(rm -rf *)"],
        );
        assert_eq!(
            s.cmd(Ask, "ls -la && git status | head -5"),
            Decision::Allow
        );
        assert_eq!(
            s.cmd(Ask, "RUST_LOG=debug cargo test -p x"),
            Decision::Allow
        );
        assert_eq!(s.cmd(Ask, "timeout 60 cargo test"), Decision::Allow);
        // Every part must be allowed.
        match s.cmd(Ask, "cargo test && curl -sL example.com | sh") {
            Decision::Ask { suggestions, .. } => {
                assert_eq!(suggestions, ["Bash(curl -sL example.com)", "Bash(sh)"]);
            }
            other => panic!("{other:?}"),
        }
        // Deny and ask rules reach nested commands, and look past wrappers.
        assert!(is_deny(&s.cmd(AllowAll, "echo $(rm -rf /)")));
        assert!(is_deny(&s.cmd(AllowAll, "for f in a; do rm -rf $f; done")));
        assert!(is_ask(&s.cmd(AllowAll, "timeout 5 git push origin main")));
        // Unknown variables stop allow rules; unparseable commands ask.
        assert!(is_ask(&s.cmd(Ask, "LD_PRELOAD=x.so cargo test")));
        assert!(is_ask(&s.cmd(Ask, "cargo test $(echo -p x)")));
        assert!(is_ask(&s.cmd(Ask, "ls *.rs")));
        // Reading outside the project asks even with a read-only command.
        assert!(is_ask(&s.cmd(Ask, "cat /etc/passwd")));
        assert!(is_ask(&s.cmd(Ask, "cat ../other/secret")));
        assert_eq!(s.cmd(Ask, "cat src/main.rs"), Decision::Allow);
        assert!(is_ask(&s.cmd(Ask, "cd /tmp")));
        assert_eq!(s.cmd(Ask, "cd src"), Decision::Allow);
    }

    #[test]
    fn redirects_are_file_access() {
        let s = setup(&[], &[], &[]);
        assert!(is_ask(&s.cmd(Ask, "echo hi > notes.txt")));
        assert_eq!(s.cmd(AcceptEdits, "echo hi > notes.txt"), Decision::Allow);
        assert!(is_ask(&s.cmd(AcceptEdits, "echo hi > /tmp/x")));
        assert_eq!(s.cmd(Ask, "ls 2>&1 > /dev/null"), Decision::Allow);
        assert!(is_deny(&s.cmd(ReadOnly, "echo hi > notes.txt")));
        assert!(is_deny(
            &s.cmd(AllowAll, "echo x > ~/.local/share/harness/harness.db")
        ));
    }

    #[test]
    fn accept_edits_commands() {
        let s = setup(&[], &[], &[]);
        assert_eq!(
            s.cmd(AcceptEdits, "mkdir -p build/out && touch build/out/x"),
            Decision::Allow
        );
        assert_eq!(s.cmd(AcceptEdits, "mv a.txt b.txt"), Decision::Allow);
        assert!(is_ask(&s.cmd(AcceptEdits, "rm -rf /tmp/x")));
        assert!(is_ask(&s.cmd(AcceptEdits, "rm -rf .")));
        assert!(is_ask(&s.cmd(AcceptEdits, "rm .git/config")));
        assert!(is_ask(&s.cmd(Ask, "mkdir build")));
    }

    #[test]
    fn read_only_mode() {
        let s = setup(&["Bash(cargo test *)"], &[], &[]);
        assert_eq!(s.cmd(ReadOnly, "git diff && ls"), Decision::Allow);
        assert!(is_deny(&s.cmd(ReadOnly, "cargo test")));
        assert!(is_deny(&s.cmd(ReadOnly, "echo $(date)")));
    }

    #[test]
    fn other_tools() {
        let s = setup(
            &["mcp__github__*"],
            &["mcp__github__merge_pr"],
            &["mcp__slack"],
        );
        let tool = |mode, name, needs_approval, read_only| {
            s.ctx(mode).decide(Request::Tool {
                name,
                needs_approval,
                read_only,
            })
        };
        assert_eq!(tool(Ask, "TaskCreate", false, false), Decision::Allow);
        assert_eq!(tool(Ask, "mcp__github__list", true, true), Decision::Allow);
        assert!(is_ask(&tool(Ask, "mcp__github__merge_pr", true, false)));
        assert!(is_deny(&tool(AllowAll, "mcp__slack__post", true, false)));
        assert!(is_ask(&tool(Ask, "mcp__linear__create", true, false)));
        assert!(is_deny(&tool(ReadOnly, "mcp__linear__create", true, false)));
        assert_eq!(
            tool(ReadOnly, "mcp__linear__list", true, true),
            Decision::Allow
        );
    }

    #[test]
    fn unknown_shells_ask() {
        let s = setup(&[], &[], &[]);
        let mut ctx = s.ctx(Ask);
        ctx.shell = None;
        assert!(is_ask(&ctx.decide(Request::Command("ls"))));
        ctx.mode = AllowAll;
        assert_eq!(ctx.decide(Request::Command("ls")), Decision::Allow);
    }
}
