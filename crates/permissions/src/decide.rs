//! Deciding one call (docs/architecture/tools.md, "Order of checks"): built-in
//! protections, then deny rules, ask rules, protected paths, allow rules, and finally the
//! session's mode.

use std::path::{Path, PathBuf};

use hame_proto::control::config::PermissionMode;

use hame_shell::powershell::Parsed;
use hame_shell::{Command, SearchPath, Shell};

use crate::commands::Vouched;
use crate::paths;
use crate::rules::RuleSet;

/// Approval offers at most this many rules for one command.
const MAX_SUGGESTIONS: usize = 5;

/// What a tool call wants to do.
#[derive(Debug, Clone, Copy)]
pub enum Request<'a> {
    Command(&'a str),
    /// A PowerShell command, as PowerShell's parser read it.
    PowerShell(&'a Parsed),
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
    /// Where that shell finds programs.
    pub search_path: &'a SearchPath,

    pub cwd: &'a Path,
    pub home: &'a Path,
    /// The folders the agent works in (the project and any added folders): reads inside
    /// run, and Accept-edits writes inside run.
    pub roots: &'a [PathBuf],
    /// Hame's own data: never read or written, whatever the rules or mode.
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
    /// In auto mode, the reviewer decides what the mode would have asked a person.
    Review {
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
    /// In auto mode: what Accept edits allows runs, an ask rule still asks a person, and
    /// the rest goes to the reviewer, with allow rules that run any code set aside.
    pub fn decide(&self, request: Request) -> Decision {
        if self.mode != PermissionMode::Auto {
            return self.decide_in_mode(request);
        }
        let rules = RuleSet {
            allow: self
                .rules
                .allow
                .iter()
                .filter(|rule| !rule.runs_any_code())
                .cloned()
                .collect(),
            ..self.rules.clone()
        };
        let edits = Context {
            mode: PermissionMode::AcceptEdits,
            rules: &rules,
            ..self.clone()
        };
        let decision = edits.decide_in_mode(request);
        let Decision::Ask { reason, .. } = decision else {
            return decision;
        };

        // Allow all still asks only where a rule says so.
        let everything = Context {
            mode: PermissionMode::AllowAll,
            ..self.clone()
        };
        match everything.decide_in_mode(request) {
            ask @ Decision::Ask { .. } => ask,
            _ => Decision::Review { reason },
        }
    }

    fn decide_in_mode(&self, request: Request) -> Decision {
        match request {
            Request::Read(path) => self.read(path),
            Request::Write(path) => self.write(path),
            Request::Command(command) => self.run(command),
            Request::PowerShell(parsed) => self.run_powershell(parsed),
            Request::Tool {
                name,
                needs_approval,
                read_only,
            } => self.tool(name, needs_approval, read_only),
        }
    }

    pub(crate) fn read(&self, path: &Path) -> Decision {
        let rules = self.rules;
        if self.forbidden(path) {
            return Decision::deny(format!(
                "{} belongs to hame itself; agents can't read it",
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

    pub(crate) fn write(&self, path: &Path) -> Decision {
        let rules = self.rules;
        if self.forbidden(path) {
            return Decision::deny(format!(
                "{} belongs to hame itself; agents can't change it",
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
        let parsed = shell.parse(command, self.search_path);

        // Deny and ask rules match any command anywhere in it, however nested.
        let mut asked_by = None;
        for form in parsed.all.iter().flat_map(|words| self.rule_forms(words)) {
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
                return Decision::deny(format!("{} belongs to hame itself", target.display()));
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

        let mut unapproved: Vec<Vouched> = Vec::new();
        let mut unvouched: Vec<String> = Vec::new();
        let mut read_only = true;
        let mut cwds = Some(vec![self.cwd.to_path_buf()]);
        for part in &plain.commands {
            let approval = Vouched::new(part).map(|command| {
                let only_reads = command.is_read_only()
                    && self.in_every(&cwds, |ctx| ctx.reads_stay_inside(&command));
                let allowed = only_reads
                    || self
                        .rules
                        .allow
                        .iter()
                        .any(|r| r.matches_command(&command.text()))
                    || (self.mode == PermissionMode::AcceptEdits
                        && self.in_every(&cwds, |ctx| ctx.may_edit(&command)));

                (command, only_reads, allowed)
            });
            self.follow_cd(&mut cwds, part);

            match approval {
                Some((command, only_reads, allowed)) => {
                    read_only &= only_reads;
                    if !allowed {
                        unapproved.push(command);
                    }
                }
                None => {
                    read_only = false;
                    unvouched.push(part.text());
                }
            }
        }

        // Redirects are file access: writes like Write, reads like Read, judged from every
        // folder a `cd` may have left the command in.
        let mut redirect_reason = None;
        for redirect in &plain.redirects {
            read_only &= !redirect.write;
            let Some(dirs) = &cwds else {
                redirect_reason = redirect_reason
                    .or_else(|| Some("it redirects after a `cd` to an unknown folder".into()));
                continue;
            };
            for dir in dirs {
                let from = self.moved_to(dir);
                let target = from.resolve(&redirect.target);
                let decision = if redirect.write {
                    from.write(&target)
                } else {
                    from.read(&target)
                };
                match decision {
                    Decision::Allow => {}
                    Decision::Deny { reason } => return Decision::deny(reason),
                    Decision::Ask { reason, .. } | Decision::Review { reason } => {
                        redirect_reason = redirect_reason.or(Some(reason));
                    }
                }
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
            .map(Vouched::text)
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
    pub(crate) fn reads_stay_inside(&self, command: &Vouched) -> bool {
        let words = command.words();
        let paths_inside = words[1..].iter().all(|arg| {
            let looks_like_path =
                arg.starts_with(['/', '\\', '~']) || arg.contains("..") || paths::has_drive(arg);
            if !looks_like_path {
                return true;
            }

            let path = self.resolve(arg);
            self.in_project(&path) || self.in_session(&path)
        });
        // `cd` alone goes home, and `cd -` back to wherever it was.
        let cd_inside = words[0] != "cd"
            || words
                .get(1)
                .is_some_and(|dir| dir != "-" && self.in_project(&self.resolve(dir)));
        // Relative paths are inside only when the folder they're read from is.
        let cwd_inside = self.in_project(self.cwd) || self.in_session(self.cwd);

        cwd_inside && paths_inside && cd_inside
    }

    /// Moves `cwds`, the folders the parts after `command` may run in, when it changes folder.
    /// A `cd` can fail, so the folder before it stays possible; one to a folder that can't be
    /// known (`cd -`, `cd` alone, `popd`) leaves none known.
    fn follow_cd(&self, cwds: &mut Option<Vec<PathBuf>>, command: &Command) {
        let target = match (command.program(), command.args()) {
            ("cd" | "pushd", [dir]) if !dir.starts_with(['-', '+']) => dir,
            ("cd" | "pushd" | "popd", _) => {
                *cwds = None;
                return;
            }
            _ => return,
        };
        let Some(dirs) = cwds else {
            return;
        };

        let moved: Vec<PathBuf> = dirs
            .iter()
            .map(|dir| paths::resolve(target, dir, self.home))
            .collect();
        dirs.extend(moved);
        dirs.sort();
        dirs.dedup();
    }

    /// Whether `check` passes judged from every folder in `cwds`; never when none is known.
    pub(crate) fn in_every(
        &self,
        cwds: &Option<Vec<PathBuf>>,
        check: impl Fn(&Context) -> bool,
    ) -> bool {
        cwds.as_ref()
            .is_some_and(|dirs| dirs.iter().all(|dir| check(&self.moved_to(dir))))
    }

    /// This context with commands run from `dir`.
    pub(crate) fn moved_to<'b>(&'b self, dir: &'b Path) -> Context<'b> {
        Context {
            cwd: dir,
            ..self.clone()
        }
    }

    /// Accept-edits commands are allowed on paths inside the project, none protected, and
    /// never removing a project folder itself.
    fn may_edit(&self, command: &Vouched) -> bool {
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

    /// The forms deny and ask rules match a command's words in: as written, and without
    /// plain wrappers (`timeout 5 git push` is still `git push`). When the wrappers can't
    /// all be read, or a launcher runs the rest (`xargs rm -rf`), every tail of the words
    /// counts too: over-matching a deny rule is the safe side. Each also counts with its
    /// command's path or zsh's `zf_` dropped, as `/bin/rm` and `zf_rm` are still `rm`.
    fn rule_forms(&self, words: &[String]) -> Vec<String> {
        let command = Command::read(Vec::new(), words.to_vec(), self.search_path);
        let mut tails = vec![words];
        if command.complete && !command.is_launcher() {
            tails.push(&command.words);
        } else {
            tails.extend(command.tails());
        }

        let mut forms = Vec::new();
        for tail in tails {
            forms.push(tail.join(" "));
            let program = Command::program_of(&tail[0]);
            if program != tail[0] {
                let words: Vec<&str> = std::iter::once(program)
                    .chain(tail[1..].iter().map(String::as_str))
                    .collect();
                forms.push(words.join(" "));
            }
        }
        forms.dedup();

        forms
    }

    /// `path` made absolute against the working directory (`~` against home).
    pub(crate) fn resolve(&self, path: &str) -> PathBuf {
        paths::resolve(path, self.cwd, self.home)
    }

    pub(crate) fn in_project(&self, path: &Path) -> bool {
        self.roots.iter().any(|root| path.starts_with(root))
    }

    pub(crate) fn in_session(&self, path: &Path) -> bool {
        self.session_dirs.iter().any(|dir| path.starts_with(dir))
    }

    pub(crate) fn forbidden(&self, path: &Path) -> bool {
        self.forbidden.iter().any(|dir| path.starts_with(dir)) && !self.in_session(path)
    }
}
