//! What's known about individual commands: harmless environment variables and wrappers
//! to look past, commands that only read, commands Accept-edits mode allows, and the rule
//! to suggest when one needs approval. Modelled on Claude Code's lists
//! (docs/architecture/tools.md), deliberately narrower where flags would need a full
//! per-flag table: anything not recognized asks.

use std::time::Duration;

use crate::shell::PlainPart;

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

/// Commands that run another command in ways a prefix rule can't vouch for. A part
/// starting with one of these is never allowed by a rule or as read-only.
const EXEC_WRAPPERS: &[&str] = &[
    "watch",
    "ionice",
    "chrt",
    "setsid",
    "taskset",
    "strace",
    "ltrace",
    "script",
    "flock",
    "unshare",
    "nsenter",
    "sandbox-exec",
    "sudo",
    "doas",
    "pkexec",
    "su",
    "runuser",
    "env",
    "xargs",
    "eval",
    "exec",
    "source",
    ".",
];

/// Shells: never suggested as the start of a rule.
const SHELLS: &[&str] = &[
    "sh", "bash", "zsh", "fish", "csh", "tcsh", "ksh", "mksh", "dash", "ash", "busybox",
];

/// A plain wrapper in front of a command. Rules look past it to the command it runs;
/// clients can show it (a countdown for a timeout).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Wrapper {
    /// `timeout` or Homebrew's `gtimeout`. `duration` is `None` when it can't be read, and
    /// zero means no limit.
    Timeout {
        duration: Option<Duration>,
        kill_after: Option<Duration>,
        signal: Option<String>,
    },
    Nice {
        adjustment: i32,
    },
    Nohup,
    Time,
    Stdbuf,
    /// The `command` builtin, which skips shell functions and aliases.
    Command,
    Noglob,
}

/// A command as rules see it: the wrappers in front, then the command they run (never
/// empty).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    wrappers: Vec<Wrapper>,
    words: Vec<String>,
}

impl PlainPart {
    /// The command rules apply to, or `None` when it can't be vouched for: another
    /// variable in front, an exec wrapper, or a wrapper flag we don't know.
    pub(crate) fn command(&self) -> Option<Command> {
        if self
            .env
            .iter()
            .any(|(name, _)| !SAFE_ENV.contains(&name.as_str()))
        {
            return None;
        }

        let (wrappers, words) = Command::unwrap(&self.words)?;
        Some(Command {
            wrappers,
            words: words.to_vec(),
        })
    }
}

impl Command {
    /// The forms deny and ask rules match a command's words in: as written, and without
    /// wrappers (`timeout 5 git push` is still `git push`).
    pub(crate) fn forms(words: &[String]) -> Vec<String> {
        let written = words.join(" ");
        let unwrapped = Command::unwrap(words)
            .map(|(_, w)| w.join(" "))
            .filter(|u| *u != written);

        std::iter::once(written).chain(unwrapped).collect()
    }

    /// The leading plain wrappers and the words after them. `None` for exec wrappers,
    /// unknown wrapper flags, or a wrapper with nothing after it.
    fn unwrap(mut words: &[String]) -> Option<(Vec<Wrapper>, &[String])> {
        let mut wrappers = Vec::new();
        loop {
            let first = words.first()?.as_str();
            if EXEC_WRAPPERS.contains(&first) {
                return None;
            }

            let (wrapper, skip) = match first {
                "nohup" => (Wrapper::Nohup, 1),
                "noglob" => (Wrapper::Noglob, 1),
                "time" => (
                    Wrapper::Time,
                    1 + usize::from(words.get(1).is_some_and(|w| w == "-p")),
                ),
                // `command -v x` asks about x; it doesn't run it.
                "command" if words.get(1).is_some_and(|w| w.starts_with('-')) => {
                    return Some((wrappers, words));
                }
                "command" => (Wrapper::Command, 1),
                "nice" => Self::nice(words)?,
                "timeout" | "gtimeout" => Self::timeout(words)?,
                "stdbuf" => (Wrapper::Stdbuf, Self::stdbuf_skip(words)?),
                _ => return Some((wrappers, words)),
            };
            wrappers.push(wrapper);
            words = words.get(skip..)?;
        }
    }

    /// `nice` and how many words it takes. Without `-n` it lowers priority by 10.
    fn nice(words: &[String]) -> Option<(Wrapper, usize)> {
        match words.get(1).map(String::as_str) {
            Some("-n") => {
                let adjustment = words.get(2)?.parse().ok()?;
                Some((Wrapper::Nice { adjustment }, 3))
            }
            Some(w) if w.starts_with('-') => {
                let adjustment = w[1..].parse().ok()?;
                Some((Wrapper::Nice { adjustment }, 2))
            }
            _ => Some((Wrapper::Nice { adjustment: 10 }, 1)),
        }
    }

    /// `timeout`, its options and its duration, and how many words they take.
    fn timeout(words: &[String]) -> Option<(Wrapper, usize)> {
        let mut kill_after = None;
        let mut signal = None;
        let mut i = 1;
        loop {
            let word = words.get(i)?.as_str();
            match word {
                "--foreground" | "--preserve-status" | "-v" | "--verbose" => i += 1,
                "-k" | "--kill-after" => {
                    kill_after = Self::duration(words.get(i + 1)?);
                    i += 2;
                }
                "-s" | "--signal" => {
                    signal = Some(words.get(i + 1)?.clone());
                    i += 2;
                }
                _ if word.starts_with("--kill-after=") => {
                    kill_after = Self::duration(&word["--kill-after=".len()..]);
                    i += 1;
                }
                _ if word.starts_with("--signal=") => {
                    signal = Some(word["--signal=".len()..].to_string());
                    i += 1;
                }
                _ if word.starts_with('-') => return None,
                _ => {
                    let timeout = Wrapper::Timeout {
                        duration: Self::duration(word),
                        kill_after,
                        signal,
                    };

                    return Some((timeout, i + 1));
                }
            }
        }
    }

    /// A duration as GNU `timeout` reads it: a number of seconds, or with an `s`, `m`, `h`
    /// or `d` suffix; fractions allowed.
    fn duration(text: &str) -> Option<Duration> {
        let (number, unit) = match text.char_indices().last()? {
            (at, 's') => (&text[..at], 1.0),
            (at, 'm') => (&text[..at], 60.0),
            (at, 'h') => (&text[..at], 3600.0),
            (at, 'd') => (&text[..at], 86_400.0),
            _ => (text, 1.0),
        };
        let seconds: f64 = number.parse().ok()?;

        Duration::try_from_secs_f64(seconds * unit).ok()
    }

    /// How many words `stdbuf` and its options take.
    fn stdbuf_skip(words: &[String]) -> Option<usize> {
        let mut i = 1;
        while let Some(w) = words.get(i) {
            if matches!(w.as_str(), "-i" | "-o" | "-e") {
                i += 2;
            } else if w.starts_with("-i") || w.starts_with("-o") || w.starts_with("-e") {
                i += 1;
            } else if w.starts_with('-') {
                return None;
            } else {
                break;
            }
        }

        Some(i)
    }

    /// The wrappers in front of the command, outermost first.
    pub fn wrappers(&self) -> &[Wrapper] {
        &self.wrappers
    }

    /// The command the wrappers run.
    pub fn words(&self) -> &[String] {
        &self.words
    }

    pub(crate) fn text(&self) -> String {
        self.words.join(" ")
    }

    fn name(&self) -> &str {
        &self.words[0]
    }

    fn args(&self) -> Vec<&str> {
        self.words[1..].iter().map(String::as_str).collect()
    }

    /// Whether it only reads.
    pub(crate) fn is_read_only(&self) -> bool {
        let args = self.args();
        match self.name() {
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
    pub(crate) fn edit_targets(&self) -> Option<Vec<&str>> {
        let args = self.args();
        match self.name() {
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
    fn sed_files<'a>(args: &[&'a str]) -> Option<Vec<&'a str>> {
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
        let first = self.name();
        if SHELLS.contains(&first) || EXEC_WRAPPERS.contains(&first) {
            return self.text();
        }

        match self.words.get(1) {
            Some(second) if Self::is_subcommand(second) => format!("{first} {second} *"),
            _ => self.text(),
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
