//! Permission policy for single commands: which ones rules may approve, which only read,
//! which Accept-edits mode allows, and the rule to suggest. Modelled on Claude Code's lists
//! (docs/architecture/tools.md), deliberately narrower where flags would need a full
//! per-flag table: anything not recognized asks.

use harness_shell::Command;

/// Environment variables that don't change what a command does in a way that matters for
/// permissions. Any other assignment in front of a command stops allow rules matching it.
const SAFE_ENV: &[&str] = &[
    "GOEXPERIMENT",
    "GOOS",
    "GOARCH",
    "CGO_ENABLED",
    "GO111MODULE",
    "RUST_BACKTRACE",
    "RUST_LOG",
    "NODE_ENV",
    "PYTHONUNBUFFERED",
    "PYTHONDONTWRITEBYTECODE",
    "PYTEST_DISABLE_PLUGIN_AUTOLOAD",
    "PYTEST_DEBUG",
    "LANG",
    "LANGUAGE",
    "LC_ALL",
    "LC_CTYPE",
    "LC_TIME",
    "CHARSET",
    "TERM",
    "COLORTERM",
    "NO_COLOR",
    "FORCE_COLOR",
    "TZ",
    "LS_COLORS",
    "LSCOLORS",
    "GREP_COLOR",
    "GREP_COLORS",
    "GCC_COLORS",
    "TIME_STYLE",
    "BLOCK_SIZE",
    "BLOCKSIZE",
    "COLUMNS",
    "LINES",
    "CLICOLOR",
    "CLICOLOR_FORCE",
    "CI",
    "DEBIAN_FRONTEND",
    "GIT_TERMINAL_PROMPT",
];

/// Shells: never suggested as the start of a rule.
const SHELLS: &[&str] = &[
    "sh", "bash", "zsh", "fish", "csh", "tcsh", "ksh", "mksh", "dash", "ash", "busybox",
];

/// A command rules may approve: only harmless variables in front, every wrapper read,
/// and not launching another command.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Vouched<'a>(&'a Command);

impl<'a> Vouched<'a> {
    pub(crate) fn new(command: &'a Command) -> Option<Vouched<'a>> {
        let safe_env = command
            .env
            .iter()
            .all(|(name, _)| SAFE_ENV.contains(&name.as_str()));

        (safe_env && command.complete && !command.runs_another_command())
            .then_some(Vouched(command))
    }

    pub(crate) fn words(&self) -> &'a [String] {
        &self.0.words
    }

    pub(crate) fn text(&self) -> String {
        self.0.text()
    }

    fn args(&self) -> Vec<&'a str> {
        self.0.args().iter().map(String::as_str).collect()
    }

    /// Whether it only reads.
    pub(crate) fn is_read_only(&self) -> bool {
        let args = self.args();
        match self.0.name() {
            "cat" | "head" | "tail" | "wc" | "stat" | "strings" | "hexdump" | "od" | "nl"
            | "id" | "uname" | "free" | "df" | "du" | "locale" | "groups" | "nproc"
            | "basename" | "dirname" | "realpath" | "cut" | "paste" | "tr" | "column" | "tac"
            | "rev" | "fold" | "expand" | "unexpand" | "fmt" | "comm" | "cmp" | "numfmt"
            | "readlink" | "diff" | "true" | "false" | "sleep" | "type" | "expr" | "seq"
            | "tsort" | "pr" | "cal" | "uptime" | "echo" | "printf" | "ls" | "pwd" | "whoami"
            | "arch" | "jq" | "which" | "file" | "test" | "[" | "sha256sum" | "sha1sum"
            | "md5sum" | "shasum" | "pgrep" | "lsof" | "man" | "help" | "printenv" | "grep"
            | "egrep" | "fgrep" => true,
            // Forms that write.
            "uniq" => args.iter().filter(|a| !a.starts_with('-')).count() <= 1,
            "hostname" => args.is_empty(),
            "tree" => !args.iter().any(|a| a.starts_with("-o")),
            "cd" => args.len() <= 1,
            // `--pre` runs a program on each file.
            "rg" => !args.iter().any(|a| a.starts_with("--pre")),
            "sort" => !args
                .iter()
                .any(|a| a.starts_with("-o") || a.starts_with("--output")),
            "date" => !args
                .iter()
                .any(|a| a.starts_with("-s") || a.starts_with("--set")),
            "find" => !args.iter().any(|a| {
                matches!(
                    *a,
                    "-exec"
                        | "-execdir"
                        | "-ok"
                        | "-okdir"
                        | "-delete"
                        | "-fls"
                        | "-fprint"
                        | "-fprint0"
                        | "-fprintf"
                        | "-files0-from"
                )
            }),
            "ps" => !args.contains(&"e"),
            "git" => Self::git_read_only(&args),
            "docker" => matches!(args.first(), Some(&("ps" | "images" | "logs" | "inspect"))),
            "node" | "python" | "python3" | "cargo" | "rustc" | "go" | "npm" => matches!(
                args.as_slice(),
                ["--version"] | ["-v"] | ["-V"] | ["version"]
            ),
            _ => false,
        }
    }

    /// Git's reading subcommands, without options that write files or run programs. Options
    /// before the subcommand (`-c`, `--exec-path`) aren't accepted at all.
    fn git_read_only(args: &[&str]) -> bool {
        let Some((sub, rest)) = args.split_first() else {
            return false;
        };
        let risky = |a: &&str| {
            a.starts_with("--output")
                || a.starts_with("--ext-diff")
                || a.starts_with("--textconv")
                || a.starts_with("--open-files-in-pager")
                || a.starts_with("-O")
                || a.starts_with("--exec")
                || a.starts_with("--upload-pack")
        };
        if rest.iter().any(risky) {
            return false;
        }

        match *sub {
            "status" | "diff" | "log" | "show" | "shortlog" | "blame" | "ls-files"
            | "rev-parse" | "rev-list" | "describe" | "cat-file" | "for-each-ref"
            | "merge-base" | "grep" | "ls-remote" => true,
            "reflog" => matches!(rest.first(), None | Some(&"show")),
            "stash" => matches!(rest.first(), Some(&("list" | "show"))),
            "worktree" => matches!(rest.first(), Some(&"list")),
            "config" => matches!(
                rest.first(),
                Some(&("--get" | "--get-all" | "--list" | "-l"))
            ),
            "remote" => rest.is_empty() || matches!(rest, ["-v"] | ["show", _] | ["get-url", _]),
            // Listing only: anything else creates, renames or deletes.
            "branch" => rest.iter().all(|a| {
                matches!(
                    *a,
                    "-a" | "-r"
                        | "-v"
                        | "-vv"
                        | "--list"
                        | "-l"
                        | "--all"
                        | "--remotes"
                        | "--show-current"
                ) || a.starts_with("--contains")
                    || a.starts_with("--merged")
                    || a.starts_with("--no-merged")
                    || a.starts_with("--sort")
            }),
            "tag" => rest.iter().all(|a| {
                matches!(*a, "-l" | "--list" | "-n")
                    || a.starts_with("--contains")
                    || a.starts_with("--sort")
            }),
            _ => false,
        }
    }

    /// The paths an Accept-edits command touches, or `None` if it isn't one (`mkdir`,
    /// `touch`, `rm`, `rmdir`, `mv`, `cp`, `sed`) or uses a form that asks anyway, like
    /// `touch` with options.
    pub(crate) fn edit_targets(&self) -> Option<Vec<&'a str>> {
        let args = self.args();
        match self.0.name() {
            "touch" if args.iter().any(|a| a.starts_with('-')) => None,
            "sed" => Self::sed_files(&args),
            "mkdir" | "touch" | "rm" | "rmdir" | "mv" | "cp" => {
                let (options, rest) = match args.iter().position(|a| *a == "--") {
                    Some(end) => (&args[..end], &args[end + 1..]),
                    None => (&args[..], &[][..]),
                };
                let paths = options.iter().filter(|a| !a.starts_with('-')).chain(rest);

                Some(paths.copied().collect())
            }
            _ => None,
        }
    }

    /// The files `sed` edits: its arguments after the script. Scripts given with `-e` or
    /// `-f` make the files ambiguous, so those ask.
    fn sed_files<'b>(args: &[&'b str]) -> Option<Vec<&'b str>> {
        let mut operands = Vec::new();
        for arg in args {
            if *arg == "-e" || *arg == "-f" || arg.starts_with("--expression") {
                return None;
            }
            if !arg.starts_with('-') {
                operands.push(*arg);
            }
        }

        Some(operands.into_iter().skip(1).collect())
    }

    /// The rule to offer when it needs approval: its first two words and ` *`, or the exact
    /// command when that isn't a sensible prefix.
    pub(crate) fn suggested_rule(&self) -> String {
        let first = self.0.name();
        if SHELLS.contains(&first) {
            return self.0.text();
        }

        match self.0.args().first() {
            Some(second) if Self::is_subcommand(second) => format!("{first} {second} *"),
            _ => self.0.text(),
        }
    }

    /// Like `test` or `run-dev`: lowercase letters and digits, joined by `-`.
    fn is_subcommand(word: &str) -> bool {
        word.starts_with(|c: char| c.is_ascii_lowercase())
            && word.split('-').all(|piece| {
                !piece.is_empty()
                    && piece
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            })
    }
}
