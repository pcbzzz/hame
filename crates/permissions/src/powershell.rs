//! Deciding PowerShell commands (D88, docs/architecture/tools.md): rules match each
//! command by its real cmdlet and full parameter names, read-only cmdlets run, file cmdlets
//! are judged by the paths they touch, and anything a static check can't see through asks.

use std::path::{Path, PathBuf};

use hame_proto::control::config::PermissionMode;
use hame_shell::powershell::{CommandKind, Parsed, PsCommand};
use hame_shell::{Command, SearchPath};

use crate::commands::Vouched;
use crate::decide::{Context, Decision};
use crate::paths;

/// Approval offers at most this many rules for one command.
const MAX_SUGGESTIONS: usize = 5;

/// Cmdlets that only read and touch no files.
const READ_ONLY: &[&str] = &[
    "Get-Date",
    "Get-Location",
    "Get-Process",
    "Get-Command",
    "Get-Help",
    "Get-Member",
    "Get-Alias",
    "Get-Variable",
    "Get-Culture",
    "Get-Host",
    "Get-Random",
    "Get-Unique",
    "Measure-Object",
    "Select-Object",
    "Sort-Object",
    "Where-Object",
    "Group-Object",
    "Compare-Object",
    "Format-Table",
    "Format-List",
    "Format-Wide",
    "Format-Custom",
    "Out-String",
    "Out-Null",
    "Out-Host",
    "Write-Output",
    "Write-Host",
    "ConvertTo-Json",
    "ConvertFrom-Json",
    "ConvertTo-Csv",
    "ConvertFrom-Csv",
    "Join-Path",
];

/// Cmdlets that only read the files their path parameters name.
const READERS: &[&str] = &[
    "Get-ChildItem",
    "Get-Content",
    "Get-Item",
    "Get-ItemProperty",
    "Test-Path",
    "Resolve-Path",
    "Select-String",
    "Get-FileHash",
    "Import-Csv",
];

/// Cmdlets that run code a static check can't see, or change what later names mean.
const ALWAYS_ASK: &[&str] = &[
    "Invoke-Expression",
    "Invoke-Command",
    "Start-Process",
    "Start-Job",
    "Start-ThreadJob",
    "Add-Type",
    "Set-Alias",
    "New-Alias",
    "Import-Module",
    "Invoke-Item",
    "powershell",
    "powershell.exe",
    "pwsh",
    "pwsh.exe",
];

/// Cmdlets whose script block arguments are checked as part of the command.
const RUNS_BLOCKS: &[&str] = &["ForEach-Object", "Where-Object"];

/// The files a command touches.
#[derive(Debug, Default)]
struct Files {
    reads: Vec<PathBuf>,
    writes: Vec<PathBuf>,
    /// Whether it removes its writes.
    removes: bool,
}

/// What a command does, for deciding it without a rule.
enum Effect {
    /// Only reads, touching no files.
    Nothing,
    /// Reads or changes the files its parameters name.
    Files,
    /// Moves the current folder to this path.
    Location(String),
    /// A program run by name, judged by Bash's read-only list.
    Program,
    /// Anything else: only a rule approves it.
    Unknown,
}

impl Context<'_> {
    pub(crate) fn run_powershell(&self, parsed: &Parsed) -> Decision {
        // Deny and ask rules match any command anywhere in it, by its real name or as written.
        let mut asked_by = None;
        for command in &parsed.commands {
            for form in forms(command) {
                if let Some(rule) = self.rules.deny.iter().find(|r| r.matches_powershell(&form)) {
                    return Decision::Deny {
                        reason: format!("`{form}` is denied by `{}`", rule.text),
                    };
                }
                if asked_by.is_none()
                    && let Some(rule) = self.rules.ask.iter().find(|r| r.matches_powershell(&form))
                {
                    asked_by = Some(format!("`{}` asks before running `{form}`", rule.text));
                }
            }
            // Hame's own data is never touched, whatever the mode.
            if let Some(files) = files(command, self) {
                let forbidden = files
                    .reads
                    .iter()
                    .chain(&files.writes)
                    .find(|path| self.forbidden(path));
                if let Some(path) = forbidden {
                    return Decision::Deny {
                        reason: format!("{} belongs to hame itself", path.display()),
                    };
                }
            }
        }
        if let Some(reason) = asked_by {
            return Decision::Ask {
                reason,
                suggestions: Vec::new(),
            };
        }
        if self.mode == PermissionMode::AllowAll {
            return Decision::Allow;
        }

        if let Some(why) = unknowable(parsed) {
            return match self.mode {
                PermissionMode::ReadOnly => Decision::Deny {
                    reason: "the session is in read-only mode".into(),
                },
                _ => Decision::Ask {
                    reason: format!("it has {why}, which can't be checked before it runs"),
                    suggestions: Vec::new(),
                },
            };
        }

        let mut unapproved: Vec<&PsCommand> = Vec::new();
        let mut reason = None;
        let mut read_only = true;
        let mut cwds = Some(vec![self.cwd.to_path_buf()]);
        for command in &parsed.commands {
            let by_rule = command.complete
                && forms(command)
                    .iter()
                    .any(|form| self.rules.allow.iter().any(|r| r.matches_powershell(form)));
            let effect = effect(command);
            let mut allowed = true;
            match &effect {
                Effect::Nothing => {}
                Effect::Files => {
                    read_only &= !writes(command);
                    let Some(dirs) = &cwds else {
                        reason = reason.or(Some(
                            "it touches files after a `Set-Location` to an unknown folder"
                                .to_string(),
                        ));
                        if !by_rule {
                            unapproved.push(command);
                        }
                        continue;
                    };
                    for dir in dirs {
                        let from = self.moved_to(dir);
                        match from.file_decision(command) {
                            Decision::Allow => {}
                            Decision::Deny { reason } => return Decision::Deny { reason },
                            Decision::Ask { reason: why, .. }
                            | Decision::Review { reason: why } => {
                                allowed = false;
                                reason = reason.or(Some(why));
                            }
                        }
                    }
                }
                Effect::Location(target) => {
                    allowed = cwds.as_ref().is_some_and(|dirs| {
                        dirs.iter().all(|dir| {
                            path_of(target, dir, self.home).is_some_and(|p| self.in_project(&p))
                        })
                    });
                }
                Effect::Program => {
                    let words = command.words.clone();
                    let program = Command::read(Vec::new(), words, &SearchPath::new(""));
                    allowed = Vouched::new(&program).is_some_and(|vouched| {
                        vouched.is_read_only()
                            && self.in_every(&cwds, |ctx| ctx.reads_stay_inside(&vouched))
                    });
                    read_only &= allowed;
                }
                Effect::Unknown => {
                    allowed = false;
                    read_only = false;
                }
            }
            if !by_rule && !(allowed && command.static_args && command.complete) {
                unapproved.push(command);
            }
            self.follow_location(&mut cwds, command, &effect);
        }

        // Redirects are writes, judged from every folder the command may be in.
        for redirect in parsed.commands.iter().flat_map(|c| &c.redirects) {
            read_only = false;
            let Some(dirs) = cwds.as_ref().filter(|_| redirect.known) else {
                reason = reason.or(Some(
                    "it redirects to a file that can't be known before it runs".into(),
                ));
                continue;
            };
            for dir in dirs {
                let from = self.moved_to(dir);
                let Some(target) = path_of(&redirect.target, dir, self.home) else {
                    reason = reason.or(Some(format!("it redirects to {}", redirect.target)));
                    continue;
                };
                match from.write(&target) {
                    Decision::Allow => {}
                    Decision::Deny { reason } => return Decision::Deny { reason },
                    Decision::Ask { reason: why, .. } | Decision::Review { reason: why } => {
                        reason = reason.or(Some(why))
                    }
                }
            }
        }

        if self.mode == PermissionMode::ReadOnly {
            return match read_only && unapproved.is_empty() {
                true => Decision::Allow,
                false => Decision::Deny {
                    reason: "the session is in read-only mode".into(),
                },
            };
        }
        if unapproved.is_empty() && reason.is_none() {
            return Decision::Allow;
        }

        let mut suggestions: Vec<String> = unapproved
            .iter()
            .filter(|c| c.complete)
            .map(|c| format!("PowerShell({})", suggested_rule(c)))
            .collect();
        suggestions.dedup();
        suggestions.truncate(MAX_SUGGESTIONS);
        let reason = reason.unwrap_or_else(|| match unapproved.as_slice() {
            [one] => format!("run `{}`", one.written.join(" ")),
            many => format!("run {} commands", many.len()),
        });

        Decision::Ask {
            reason,
            suggestions,
        }
    }

    /// How a file cmdlet's paths decide it from this folder: each read like Read and each
    /// write like Write, and never removing a project folder itself.
    fn file_decision(&self, command: &PsCommand) -> Decision {
        let Some(files) = files(command, self) else {
            return Decision::Ask {
                reason: format!(
                    "`{}` names a path that can't be checked before it runs",
                    command.written.join(" ")
                ),
                suggestions: Vec::new(),
            };
        };
        if files.removes
            && files
                .writes
                .iter()
                .any(|path| self.roots.iter().any(|root| root.starts_with(path)))
        {
            return Decision::Ask {
                reason: "it removes the project folder".into(),
                suggestions: Vec::new(),
            };
        }

        let decisions = files
            .reads
            .iter()
            .map(|path| self.read(path))
            .chain(files.writes.iter().map(|path| self.write(path)));
        let mut asked = None;
        for decision in decisions {
            match decision {
                Decision::Allow => {}
                Decision::Deny { .. } => return decision,
                ask @ (Decision::Ask { .. } | Decision::Review { .. }) => {
                    asked = asked.or(Some(ask))
                }
            }
        }

        asked.unwrap_or(Decision::Allow)
    }

    /// Moves `cwds` past a command that changes folder. A move can fail, so the folder
    /// before it stays possible; one to a folder that can't be known leaves none known.
    fn follow_location(
        &self,
        cwds: &mut Option<Vec<PathBuf>>,
        command: &PsCommand,
        effect: &Effect,
    ) {
        let moves =
            command.is("Set-Location") || command.is("Push-Location") || command.is("Pop-Location");
        if !moves {
            return;
        }
        let Some(dirs) = cwds else {
            return;
        };
        let target = match effect {
            Effect::Location(target) if !command.repeated => target,
            _ => {
                *cwds = None;
                return;
            }
        };

        let mut moved = Vec::new();
        for dir in dirs.iter() {
            match path_of(target, dir, self.home) {
                Some(path) => moved.push(path),
                None => {
                    *cwds = None;
                    return;
                }
            }
        }
        dirs.extend(moved);
        dirs.sort();
        dirs.dedup();
    }
}

/// The forms rules match a command in: by its real name with full parameter names, and as
/// written.
fn forms(command: &PsCommand) -> Vec<String> {
    let mut forms = vec![command.words.join(" "), command.written.join(" ")];
    forms.dedup();

    forms
}

/// Why the command as a whole can't be checked, if it can't.
fn unknowable(parsed: &Parsed) -> Option<String> {
    if !parsed.errors.is_empty() {
        return Some("a syntax error".into());
    }
    if let Some(construct) = parsed.unknowable.first() {
        return Some(construct.clone());
    }

    parsed.commands.iter().find_map(|command| {
        let name = command.name.as_deref()?;
        if command.dot_sourced {
            return Some(format!("`. {name}`, which runs a script in this scope"));
        }
        if ALWAYS_ASK.iter().any(|n| n.eq_ignore_ascii_case(name)) {
            return Some(format!("`{name}`"));
        }
        if command.script_blocks > 0 && !RUNS_BLOCKS.iter().any(|n| command.is(n)) {
            return Some(format!("a script block given to `{name}`"));
        }
        // `ForEach-Object -MemberName` calls a method on each object.
        if command.is("ForEach-Object") && command.params.contains_key("MemberName") {
            return Some("a method called by `ForEach-Object`".into());
        }
        None
    })
}

fn effect(command: &PsCommand) -> Effect {
    let Some(name) = command.name.as_deref() else {
        return Effect::Unknown;
    };
    // A script found on `PATH` runs like a program: Node's `npm` is npm.ps1.
    if matches!(
        command.kind,
        CommandKind::Application | CommandKind::ExternalScript
    ) {
        return Effect::Program;
    }
    let listed = |list: &[&str]| list.iter().any(|n| n.eq_ignore_ascii_case(name));

    if listed(READ_ONLY) || listed(RUNS_BLOCKS) {
        return Effect::Nothing;
    }
    if command.is("Set-Location") || command.is("Push-Location") {
        return match path_param(command) {
            Some([target]) => Effect::Location(target.clone()),
            _ => Effect::Unknown,
        };
    }
    if listed(READERS) || writes(command) {
        return Effect::Files;
    }

    Effect::Unknown
}

/// Whether it's one of the cmdlets that change files.
fn writes(command: &PsCommand) -> bool {
    [
        "Remove-Item",
        "New-Item",
        "Move-Item",
        "Copy-Item",
        "Rename-Item",
        "Set-Content",
        "Add-Content",
        "Out-File",
        "Tee-Object",
    ]
    .iter()
    .any(|n| command.is(n))
}

/// The known values of the path a cmdlet works on: `-Path` (wildcards allowed),
/// `-LiteralPath`, or for the output cmdlets `-FilePath`. `None` when it's computed.
fn path_param(command: &PsCommand) -> Option<&[String]> {
    for param in ["Path", "LiteralPath", "FilePath"] {
        let values = command.values(param)?;
        if !values.is_empty() {
            return Some(values);
        }
    }

    Some(&[])
}

/// The files a file cmdlet touches, judged from `ctx`'s folder; `None` when a path can't be
/// known or isn't on the file system.
fn files(command: &PsCommand, ctx: &Context) -> Option<Files> {
    if !(READERS.iter().any(|n| command.is(n)) || writes(command)) {
        return Some(Files::default());
    }
    let resolve = |value: &String| path_of(value, ctx.cwd, ctx.home);
    let literal = command.params.contains_key("LiteralPath");
    let named: Vec<PathBuf> = path_param(command)?
        .iter()
        .map(|value| match literal {
            true => resolve(value),
            false => resolve(&without_wildcards(value)),
        })
        .collect::<Option<_>>()?;
    // A cmdlet given no path works in the current folder.
    let targets = match named.is_empty() {
        true => vec![ctx.cwd.to_path_buf()],
        false => named,
    };
    let destination = || -> Option<Vec<PathBuf>> {
        match command.values("Destination")? {
            [] => Some(vec![ctx.cwd.to_path_buf()]),
            values => values.iter().map(resolve).collect(),
        }
    };

    let mut files = Files::default();
    let name = command.name.as_deref().unwrap_or_default();
    match name.to_ascii_lowercase().as_str() {
        "remove-item" => {
            files.writes = targets;
            files.removes = true;
        }
        "new-item" => {
            // Links point somewhere a path check doesn't follow.
            let item_type = command.values("ItemType")?;
            if !item_type
                .iter()
                .all(|t| t.eq_ignore_ascii_case("File") || t.eq_ignore_ascii_case("Directory"))
            {
                return None;
            }
            files.writes = match command.values("Name")? {
                [] => targets,
                names => targets
                    .iter()
                    .flat_map(|dir| {
                        names
                            .iter()
                            .map(move |name| paths::normalize(&dir.join(name)))
                    })
                    .collect(),
            };
        }
        "move-item" => {
            files.writes = targets;
            files.writes.extend(destination()?);
        }
        "copy-item" => {
            files.reads = targets;
            files.writes = destination()?;
        }
        "rename-item" => {
            let new_names = command.values("NewName")?;
            files.writes = targets
                .iter()
                .flat_map(|old| {
                    let dir = old.parent().unwrap_or(old).to_path_buf();
                    new_names
                        .iter()
                        .map(move |name| paths::normalize(&dir.join(name)))
                })
                .collect();
            files.writes.extend(targets);
        }
        "set-content" | "add-content" | "out-file" | "tee-object" => files.writes = targets,
        _ => files.reads = targets,
    }

    Some(files)
}

/// `value` as an absolute path from `cwd`, or `None` when it's on another provider's drive
/// (`HKLM:`, `Env:`, `Cert:`, ...) or provider-qualified, which isn't a file at all.
fn path_of(value: &str, cwd: &Path, home: &Path) -> Option<PathBuf> {
    let other_drive = value
        .split_once(':')
        .is_some_and(|(drive, _)| drive.len() > 1 && !drive.contains(['/', '\\']));
    if other_drive || value.contains("::") {
        return None;
    }

    Some(paths::resolve(value, cwd, home))
}

/// A wildcard path cut back to the folder it searches.
fn without_wildcards(value: &str) -> String {
    let Some(at) = value.find(['*', '?', '[']) else {
        return value.to_string();
    };
    let folder_end = value[..at].rfind(['/', '\\']).map_or(0, |i| i + 1);

    match &value[..folder_end] {
        "" => ".".to_string(),
        folder => folder.to_string(),
    }
}

/// The rule to offer for a command: a cmdlet by name, a program like Bash suggests.
fn suggested_rule(command: &PsCommand) -> String {
    let name = &command.words[0];
    if !matches!(
        command.kind,
        CommandKind::Application | CommandKind::ExternalScript
    ) {
        return format!("{name} *");
    }
    let program = Command::read(Vec::new(), command.words.clone(), &SearchPath::new(""));

    match Vouched::new(&program) {
        Some(vouched) => vouched.suggested_rule(),
        None => command.words.join(" "),
    }
}
