//! One plain command read into its parts: assignments in front, the plain wrappers it runs
//! under, and the command they run.

use std::time::Duration;

use getopts::Matches;

use crate::options::{Opt, Spec};

/// Commands that run another command in a way we don't read through, like `sudo`,
/// `watch`, `xargs` or `eval`.
const LAUNCHERS: &[&str] = &[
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

/// A plain wrapper in front of a command: it changes how the command runs, not what runs.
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

/// A plain command read into its parts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    /// Variable assignments in front, like `RUST_LOG=debug`.
    pub env: Vec<(String, String)>,
    /// Plain wrappers, outermost first.
    pub wrappers: Vec<Wrapper>,
    /// The command the wrappers run. Never empty.
    pub words: Vec<String>,
    /// False when a wrapper's options weren't recognized: `words` then starts at that
    /// wrapper, since where its command begins is unknown.
    pub complete: bool,
}

/// `timeout`'s options (GNU coreutils).
const TIMEOUT: Spec = Spec(&[
    Opt::value("k", "kill-after"),
    Opt::value("s", "signal"),
    Opt::flag("v", "verbose"),
    Opt::flag("", "foreground"),
    Opt::flag("", "preserve-status"),
]);

/// `nice`'s options (GNU coreutils; BSD `nice` has only `-n`).
const NICE: Spec = Spec(&[Opt::value("n", "adjustment")]);

/// `stdbuf`'s options (GNU coreutils).
const STDBUF: Spec = Spec(&[
    Opt::value("i", "input"),
    Opt::value("o", "output"),
    Opt::value("e", "error"),
]);

/// The `time` keyword's options (bash; zsh's takes none, and `-p` is harmless there).
const TIME: Spec = Spec(&[Opt::flag("p", "")]);

/// The `command` builtin's options.
const COMMAND: Spec = Spec(&[Opt::flag("p", ""), Opt::flag("v", ""), Opt::flag("V", "")]);

/// What a command's words start with.
enum Front {
    /// A wrapper, and how many words it takes.
    Wrapper(Wrapper, usize),
    /// A wrapper whose options we can't read.
    Unread,
    /// Not a wrapper.
    Command,
}

impl Front {
    /// A wrapper whose options only change how it runs its command.
    fn plain(wrapper: Wrapper, spec: Spec, args: &[String]) -> Front {
        match spec.parse(args) {
            Some(matches) => Front::wrapping(wrapper, args, &matches),
            None => Front::Unread,
        }
    }

    /// `wrapper`, taking its name and every word before the operands `matches` left.
    fn wrapping(wrapper: Wrapper, args: &[String], matches: &Matches) -> Front {
        Front::Wrapper(wrapper, 1 + args.len() - matches.free.len())
    }

    /// `nice`: `-n N`, `--adjustment=N`, GNU's old `-N` and `--N` forms, or 10 when not
    /// given.
    fn nice(args: &[String]) -> Front {
        let legacy = args.first().and_then(|first| {
            let (negative, digits) = match first.strip_prefix("--") {
                Some(digits) => (true, digits),
                None => (false, first.strip_prefix('-')?),
            };
            let number: i32 = digits
                .chars()
                .all(|c| c.is_ascii_digit())
                .then(|| digits.parse().ok())??;

            Some(if negative { -number } else { number })
        });
        if let Some(adjustment) = legacy {
            return Front::Wrapper(Wrapper::Nice { adjustment }, 2);
        }

        let Some(matches) = NICE.parse(args) else {
            return Front::Unread;
        };
        let adjustment = match matches.opt_strs("adjustment").pop() {
            None => 10,
            Some(value) => match value.parse() {
                Ok(adjustment) => adjustment,
                Err(_) => return Front::Unread,
            },
        };

        Front::wrapping(Wrapper::Nice { adjustment }, args, &matches)
    }

    /// `timeout`: its options, then the duration, then the command.
    fn timeout(args: &[String]) -> Front {
        let Some(matches) = TIMEOUT.parse(args) else {
            return Front::Unread;
        };
        let Some(duration) = matches.free.first() else {
            return Front::Command;
        };
        let timeout = Wrapper::Timeout {
            duration: Front::duration(duration),
            kill_after: matches
                .opt_strs("kill-after")
                .pop()
                .as_deref()
                .and_then(Front::duration),
            signal: matches.opt_strs("signal").pop(),
        };

        // The duration is the first operand; the command follows it.
        let taken = 1 + args.len() - matches.free.len() + 1;

        Front::Wrapper(timeout, taken)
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

impl Command {
    /// Reads `words` (never empty) into wrappers and the command they run.
    pub fn read(env: Vec<(String, String)>, words: Vec<String>) -> Command {
        let mut wrappers = Vec::new();
        let mut rest = &words[..];
        let complete = loop {
            match Self::front(rest) {
                Front::Command => break true,
                Front::Unread => break false,
                // A wrapper with nothing after it is just a command.
                Front::Wrapper(_, taken) if taken >= rest.len() => break true,
                Front::Wrapper(wrapper, taken) => {
                    wrappers.push(wrapper);
                    rest = &rest[taken..];
                }
            }
        };

        Command {
            env,
            wrappers,
            words: rest.to_vec(),
            complete,
        }
    }

    /// What `words` (never empty) starts with.
    fn front(words: &[String]) -> Front {
        let (name, args) = words.split_first().expect("a command has a name");
        match name.as_str() {
            "nohup" => Front::plain(Wrapper::Nohup, Spec(&[]), args),
            "noglob" => Front::plain(Wrapper::Noglob, Spec(&[]), args),
            "time" => Front::plain(Wrapper::Time, TIME, args),
            "stdbuf" => Front::plain(Wrapper::Stdbuf, STDBUF, args),
            "command" => match COMMAND.parse(args) {
                // `command -v x` describes x; it doesn't run it.
                Some(matches) if matches.opt_present("v") || matches.opt_present("V") => {
                    Front::Command
                }
                Some(matches) => Front::wrapping(Wrapper::Command, args, &matches),
                None => Front::Unread,
            },
            "nice" => Front::nice(args),
            "timeout" | "gtimeout" => Front::timeout(args),
            _ => Front::Command,
        }
    }

    /// The command's name: its first word after the wrappers.
    pub fn name(&self) -> &str {
        &self.words[0]
    }

    /// The words after the name.
    pub fn args(&self) -> &[String] {
        &self.words[1..]
    }

    /// The command the wrappers run, as one line.
    pub fn text(&self) -> String {
        self.words.join(" ")
    }

    /// Whether the command launches another command we don't read through (`sudo make`,
    /// `watch ls`, `xargs rm`).
    pub fn runs_another_command(&self) -> bool {
        LAUNCHERS.contains(&self.name())
    }
}
