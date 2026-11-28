//! One plain command read into its parts: assignments in front, the wrappers it runs
//! under (read so they can be looked past; only what the UI shows is kept), and the command
//! they run.

use std::path::Path;
use std::time::Duration;

use getopts::Matches;

use crate::SearchPath;
use crate::options::{Opt, Spec};

/// Shells: they run whatever script they're given or read.
const SHELLS: &[&str] = &[
    "sh", "bash", "zsh", "dash", "ash", "hush", "ksh", "mksh", "rbash", "fish", "csh", "tcsh",
];

/// Commands that run another command in a way we don't read through, like `xargs`,
/// `watch` or `su`.
const LAUNCHERS: &[&str] = &[
    "watch",
    "strace",
    "ltrace",
    "script",
    "flock",
    "unshare",
    "nsenter",
    "sandbox-exec",
    "su",
    "runuser",
    "xargs",
    "eval",
    "source",
    ".",
    "screen",
    "tmux",
    "busybox",
    "toybox",
    "wsl",
    "chroot",
    "parallel",
    "at",
    "batch",
    "coproc",
];

/// How far into a launcher's words the command it runs may start: its own options end well
/// before this, and trying every tail of a long command would make checking it quadratic.
const TAIL_WINDOW: usize = 32;

/// Commands zsh's `zsh/files` module also provides as `zf_` builtins, like `zf_rm`.
const ZSH_FILE_BUILTINS: &[&str] = &[
    "chgrp", "chmod", "chown", "ln", "mkdir", "mv", "rm", "rmdir", "sync",
];

/// A time limit a `timeout` wrapper puts on its command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Timeout {
    /// `None` when it can't be read; zero means no limit.
    pub duration: Option<Duration>,
    pub kill_after: Option<Duration>,
    pub signal: Option<String>,
}

/// A plain command read into its parts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    /// Variable assignments in front, like `RUST_LOG=debug`, and those wrappers set
    /// (`env FOO=1`, `sudo FOO=1`).
    pub env: Vec<(String, String)>,
    /// The time limit from a `timeout` wrapper; with several, the one that fires first.
    pub timeout: Option<Timeout>,
    /// Run with raised privileges, under `sudo`, `doas` or `pkexec`.
    pub privileged: bool,

    /// The command the wrappers run. Never empty.
    pub words: Vec<String>,
    /// False when a wrapper's command line couldn't be read: `words` then starts at that
    /// wrapper, since where its command begins is unknown.
    pub complete: bool,
}

impl Command {
    /// Reads `words` (never empty) into the command the wrappers run, peeling one wrapper
    /// at a time. A wrapper named by path counts only inside `path`.
    pub fn read(
        mut env: Vec<(String, String)>,
        mut words: Vec<String>,
        path: &SearchPath,
    ) -> Command {
        let mut timeout: Option<Timeout> = None;
        let mut privileged = false;
        let complete = loop {
            match Layer::of(&words, path) {
                Layer::Wrapper(wrapping, rest) => {
                    env.extend(wrapping.env);
                    timeout = match (timeout, wrapping.timeout) {
                        (Some(outer), Some(inner)) => Some(outer.min(inner)),
                        (outer, inner) => outer.or(inner),
                    };
                    privileged |= wrapping.privileged;
                    words = rest;
                }
                Layer::Command => break true,
                Layer::RootShell => {
                    privileged = true;
                    break true;
                }
                Layer::Unreadable => break false,
            }
        };

        Command {
            env,
            timeout,
            privileged,
            words,
            complete,
        }
    }

    /// The command's name: its first word after the wrappers.
    pub fn name(&self) -> &str {
        &self.words[0]
    }

    /// The program its name runs: `rm` for `/bin/rm` and for zsh's `zf_rm`.
    pub fn program(&self) -> &str {
        Self::program_of(self.name())
    }

    /// The program a command name runs, without its path or zsh's `zf_` prefix.
    pub fn program_of(name: &str) -> &str {
        let file_name = Self::file_name(name);

        match file_name.strip_prefix("zf_") {
            Some(builtin) if ZSH_FILE_BUILTINS.contains(&builtin) => builtin,
            _ => file_name,
        }
    }

    /// The words after the name.
    pub fn args(&self) -> &[String] {
        &self.words[1..]
    }

    /// The command the wrappers run, as one line.
    pub fn text(&self) -> String {
        self.words.join(" ")
    }

    /// Whether it launches another command we don't read through (`xargs rm`, `watch ls`,
    /// `find -exec rm`).
    pub fn is_launcher(&self) -> bool {
        let find_runs = self.program() == "find"
            && self
                .args()
                .iter()
                .any(|a| matches!(a.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir"));

        LAUNCHERS.contains(&self.program()) || find_runs
    }

    /// The word lists after its name that may be the command it runs, for a launcher or a
    /// wrapper that couldn't be read: each tail starting within `TAIL_WINDOW` words.
    pub fn tails(&self) -> impl Iterator<Item = &[String]> {
        (1..self.words.len().min(TAIL_WINDOW)).map(|at| &self.words[at..])
    }

    /// Whether it's a shell, which runs whatever script it's given or reads.
    pub fn is_shell(&self) -> bool {
        SHELLS.contains(&self.program())
    }

    fn file_name(word: &str) -> &str {
        Path::new(word)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(word)
    }
}

impl Timeout {
    fn read(matches: &Matches, operands: &[String]) -> Timeout {
        let last = |name: &str| matches.opt_strs(name).pop();

        Timeout {
            duration: Self::duration(&operands[0]),
            kill_after: last("kill-after").as_deref().and_then(Self::duration),
            signal: last("signal"),
        }
    }

    /// Of two nested timeouts, the one that stops the command first. One whose duration
    /// can't be read can't be compared, so a known one wins.
    fn min(self, other: Timeout) -> Timeout {
        match (self.duration, other.duration) {
            (Some(a), Some(b)) if b < a => other,
            (None, Some(_)) => other,
            _ => self,
        }
    }

    /// A duration as GNU `timeout` reads it: a number of seconds, or with an `s`, `m`, `h`
    /// or `d` suffix; fractions allowed. Negative or non-finite durations aren't read.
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
}

/// The outermost layer of a command's words.
enum Layer {
    /// A wrapper, what it changes, and the words of the command it runs.
    Wrapper(Wrapping, Vec<String>),
    /// A wrapper whose command line can't be read.
    Unreadable,
    /// The command itself.
    Command,
    /// A privileged wrapper with nothing to run, like `sudo -s`: it starts a root shell.
    RootShell,
}

/// What one wrapper changes about the command it runs.
struct Wrapping {
    env: Vec<(String, String)>,
    timeout: Option<Timeout>,
    privileged: bool,
}

impl Layer {
    /// The outermost layer of `words` (never empty). A wrapper named by path counts when the
    /// path is where `path` finds programs, so `/usr/bin/nice` is `nice` but `/tmp/nice` is
    /// just some program.
    fn of(words: &[String], path: &SearchPath) -> Layer {
        let (name, args) = words.split_first().expect("a command has a name");
        if !path.finds(name) {
            return Layer::Command;
        }
        let name = Command::file_name(name);

        match WRAPPERS.iter().find(|w| w.names.contains(&name)) {
            Some(syntax) => syntax.peel(args),
            None => Layer::Command,
        }
    }
}

/// How one wrapper's command line reads: options, then its own operands, then the command
/// it runs.
struct Syntax {
    names: &'static [&'static str],
    options: Spec,
    /// Operands the wrapper takes before the command, like `timeout`'s duration.
    operands: usize,
    /// Takes `NAME=VALUE` operands before the command, like `env`.
    assignments: bool,
    /// Rewrites spellings getopts doesn't read into ones it does.
    normalize: fn(&[String]) -> Vec<String>,
    /// Whether the options and operands make it a wrapper: `command -v` describes instead of
    /// running, and `nice -n abc` fails without running anything.
    accepts: fn(&Matches) -> bool,
    /// The time limit it sets, for `timeout`.
    limit: Option<fn(&Matches, &[String]) -> Timeout>,
    /// Runs its command with raised privileges.
    privileged: bool,
}

impl Syntax {
    const PLAIN: Syntax = Syntax {
        names: &[],
        options: Spec(&[]),
        operands: 0,
        assignments: false,
        normalize: <[String]>::to_vec,
        accepts: |_| true,
        limit: None,
        privileged: false,
    };

    fn peel(&self, args: &[String]) -> Layer {
        let Some(matches) = self.options.parse(&(self.normalize)(args)) else {
            return Layer::Unreadable;
        };
        if !(self.accepts)(&matches) {
            return Layer::Unreadable;
        }

        // A wrapper with nothing to run is just a command (`timeout 5`, `nice`, `env A=1`).
        let Some((operands, rest)) = matches.free.split_at_checked(self.operands) else {
            return Layer::Command;
        };
        let env: Vec<(String, String)> = if self.assignments {
            rest.iter().map_while(|w| Self::assignment(w)).collect()
        } else {
            Vec::new()
        };
        let command = &rest[env.len()..];
        if command.is_empty() && self.privileged {
            return Layer::RootShell;
        }
        if command.is_empty() {
            return Layer::Command;
        }

        let wrapping = Wrapping {
            env,
            timeout: self.limit.map(|limit| limit(&matches, operands)),
            privileged: self.privileged,
        };

        Layer::Wrapper(wrapping, command.to_vec())
    }

    /// `env` and `sudo` take any word with an `=` before the command as an assignment.
    fn assignment(word: &str) -> Option<(String, String)> {
        let (name, value) = word.split_once('=')?;

        Some((name.to_string(), value.to_string()))
    }

    /// Whether the first operand is a number, like `chrt`'s priority: newer `chrt` makes it
    /// optional, so a command there must not be taken for it.
    fn numeric_operand(matches: &Matches) -> bool {
        matches
            .free
            .first()
            .is_some_and(|operand| operand.parse::<i32>().is_ok())
    }
}

/// GNU and BSD `env`. Left out, so they read as incomplete: `-C` (changes the working folder,
/// which could fool a check of the paths a command reads), `-S` (splits a string into the
/// command), `-a` and `-P` (change which program runs or how it sees its name).
const ENV_OPTIONS: Spec = Spec(&[
    Opt::flag("i", "ignore-environment"),
    Opt::value("u", "unset"),
    Opt::flag("v", "debug"),
    Opt::optional("block-signal"),
    Opt::optional("default-signal"),
    Opt::optional("ignore-signal"),
    Opt::flag("", "list-signal-handling"),
]);

/// The wrappers looked past, with the options of their GNU, util-linux or BSD versions.
/// Options that stop it running a command, act on other processes, or change the folder it
/// runs in are left out, so those spellings read as incomplete.
const WRAPPERS: &[Syntax] = &[
    Syntax {
        names: &["timeout", "gtimeout"],
        options: Spec(&[
            Opt::value("k", "kill-after"),
            Opt::value("s", "signal"),
            Opt::flag("v", "verbose"),
            Opt::flag("", "foreground"),
            Opt::flag("", "preserve-status"),
        ]),
        operands: 1,
        limit: Some(Timeout::read),
        ..Syntax::PLAIN
    },
    Syntax {
        names: &["nice"],
        options: Spec(&[Opt::value("n", "adjustment")]),
        accepts: |m| {
            m.opt_strs("adjustment")
                .iter()
                .all(|a| a.parse::<i32>().is_ok())
        },
        normalize: |args| {
            let Some((first, rest)) = args.split_first() else {
                return Vec::new();
            };
            let digits = first.strip_prefix("--").or_else(|| first.strip_prefix('-'));
            let old = digits.filter(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit()));
            let Some(digits) = old else {
                return args.to_vec();
            };
            let adjustment = if first.starts_with("--") {
                format!("-{digits}")
            } else {
                digits.to_string()
            };

            ["-n".to_string(), adjustment]
                .into_iter()
                .chain(rest.iter().cloned())
                .collect()
        },
        ..Syntax::PLAIN
    },
    Syntax {
        names: &["stdbuf"],
        options: Spec(&[
            Opt::value("i", "input"),
            Opt::value("o", "output"),
            Opt::value("e", "error"),
        ]),
        ..Syntax::PLAIN
    },
    // The bash keyword's `-p`, GNU `time` and BSD `time`. `-o` writes a file.
    Syntax {
        names: &["time", "gtime"],
        options: Spec(&[
            Opt::flag("p", "portability"),
            Opt::value("f", "format"),
            Opt::flag("v", "verbose"),
            Opt::flag("q", "quiet"),
            Opt::flag("l", ""),
            Opt::flag("h", ""),
        ]),
        ..Syntax::PLAIN
    },
    Syntax {
        names: &["command"],
        options: Spec(&[Opt::flag("p", ""), Opt::flag("v", ""), Opt::flag("V", "")]),
        accepts: |m| !m.opt_present("v") && !m.opt_present("V"),
        ..Syntax::PLAIN
    },
    // zsh's precommand modifiers, `builtin` and `nohup`. `exec -a` changes the name a
    // program sees, which multi-call programs act on.
    Syntax {
        names: &["nohup", "noglob", "nocorrect", "builtin", "-"],
        ..Syntax::PLAIN
    },
    Syntax {
        names: &["exec"],
        options: Spec(&[Opt::flag("c", ""), Opt::flag("l", "")]),
        ..Syntax::PLAIN
    },
    Syntax {
        names: &["env"],
        options: ENV_OPTIONS,
        assignments: true,
        normalize: |args| {
            let Some(matches) = ENV_OPTIONS.parse(args) else {
                return args.to_vec();
            };
            if matches.free.first().map(String::as_str) != Some("-") {
                return args.to_vec();
            }
            let options = &args[..args.len() - matches.free.len()];

            std::iter::once("-i".to_string())
                .chain(options.iter().cloned())
                .chain(matches.free[1..].iter().cloned())
                .collect()
        },
        ..Syntax::PLAIN
    },
    Syntax {
        names: &["caffeinate"],
        options: Spec(&[
            Opt::flag("d", ""),
            Opt::flag("i", ""),
            Opt::flag("m", ""),
            Opt::flag("s", ""),
            Opt::flag("u", ""),
            Opt::value("t", ""),
            Opt::value("w", ""),
        ]),
        ..Syntax::PLAIN
    },
    Syntax {
        names: &["unbuffer"],
        options: Spec(&[Opt::flag("p", "")]),
        ..Syntax::PLAIN
    },
    Syntax {
        names: &["ionice"],
        options: Spec(&[
            Opt::value("c", "class"),
            Opt::value("n", "classdata"),
            Opt::flag("t", "ignore"),
        ]),
        ..Syntax::PLAIN
    },
    Syntax {
        names: &["chrt"],
        options: Spec(&[
            Opt::flag("b", "batch"),
            Opt::flag("d", "deadline"),
            Opt::flag("f", "fifo"),
            Opt::flag("i", "idle"),
            Opt::flag("o", "other"),
            Opt::flag("r", "rr"),
            Opt::flag("R", "reset-on-fork"),
            Opt::value("T", "sched-runtime"),
            Opt::value("P", "sched-period"),
            Opt::value("D", "sched-deadline"),
            Opt::flag("v", "verbose"),
        ]),
        operands: 1,
        accepts: Syntax::numeric_operand,
        ..Syntax::PLAIN
    },
    Syntax {
        names: &["taskset"],
        options: Spec(&[Opt::flag("c", "cpu-list"), Opt::flag("a", "all-tasks")]),
        operands: 1,
        ..Syntax::PLAIN
    },
    Syntax {
        names: &["setsid"],
        options: Spec(&[
            Opt::flag("c", "ctty"),
            Opt::flag("f", "fork"),
            Opt::flag("w", "wait"),
        ]),
        ..Syntax::PLAIN
    },
    // `-e` edits files, `-l`, `-v`, `-K` and `-V` run nothing, `-h` takes an optional host
    // getopts can't read, and `-D` changes the working folder.
    Syntax {
        names: &["sudo"],
        options: Spec(&[
            Opt::value("u", "user"),
            Opt::value("g", "group"),
            Opt::value("C", "close-from"),
            Opt::value("p", "prompt"),
            Opt::value("r", "role"),
            Opt::value("t", "type"),
            Opt::value("T", "command-timeout"),
            Opt::value("R", "chroot"),
            Opt::value("a", ""),
            Opt::value("c", ""),
            Opt::flag("A", "askpass"),
            Opt::flag("b", "background"),
            Opt::flag("B", "bell"),
            Opt::flag("E", ""),
            Opt::optional("preserve-env"),
            Opt::flag("H", "set-home"),
            Opt::flag("k", "reset-timestamp"),
            Opt::flag("n", "non-interactive"),
            Opt::flag("P", "preserve-groups"),
            Opt::flag("S", "stdin"),
            Opt::flag("N", "no-update"),
            Opt::flag("i", "login"),
            Opt::flag("s", "shell"),
        ]),
        assignments: true,
        privileged: true,
        ..Syntax::PLAIN
    },
    // `-C` checks a config and `-L` clears credentials, running nothing.
    Syntax {
        names: &["doas"],
        options: Spec(&[Opt::value("u", ""), Opt::flag("n", ""), Opt::flag("s", "")]),
        privileged: true,
        ..Syntax::PLAIN
    },
    Syntax {
        names: &["pkexec"],
        options: Spec(&[
            Opt::value("u", "user"),
            Opt::flag("", "disable-internal-agent"),
            Opt::flag("", "keep-cwd"),
        ]),
        privileged: true,
        ..Syntax::PLAIN
    },
];
