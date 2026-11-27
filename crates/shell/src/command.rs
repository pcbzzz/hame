//! One plain command read into its parts: assignments in front, the wrappers it runs
//! under (read so they can be looked past; only a timeout is kept), and the command they
//! run.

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
    /// Variable assignments in front, like `RUST_LOG=debug`.
    pub env: Vec<(String, String)>,
    /// The time limit from a `timeout` wrapper; with several, the one that fires first.
    pub timeout: Option<Timeout>,
    /// The command the wrappers run. Never empty.
    pub words: Vec<String>,
    /// False when a wrapper's command line couldn't be read: `words` then starts at that
    /// wrapper, since where its command begins is unknown.
    pub complete: bool,
}

impl Command {
    /// Reads `words` (never empty) into the command the wrappers run, peeling one wrapper
    /// at a time.
    pub fn read(env: Vec<(String, String)>, mut words: Vec<String>) -> Command {
        let mut timeout: Option<Timeout> = None;
        let complete = loop {
            match Layer::of(&words) {
                Layer::Wrapper(limit, rest) => {
                    timeout = match (timeout, limit) {
                        (Some(outer), Some(inner)) => Some(outer.first_to_fire(inner)),
                        (outer, inner) => outer.or(inner),
                    };
                    words = rest;
                }
                Layer::Command => break true,
                Layer::Unreadable => break false,
            }
        };

        Command {
            env,
            timeout,
            words,
            complete,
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

    /// Whether it launches another command we don't read through (`sudo make`,
    /// `watch ls`, `xargs rm`).
    pub fn is_launcher(&self) -> bool {
        LAUNCHERS.contains(&self.name())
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
    fn first_to_fire(self, other: Timeout) -> Timeout {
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
    /// A wrapper (with the time limit it sets, if any) and the words of the command it runs.
    Wrapper(Option<Timeout>, Vec<String>),
    /// A wrapper whose command line can't be read.
    Unreadable,
    /// The command itself.
    Command,
}

impl Layer {
    /// The outermost layer of `words` (never empty).
    fn of(words: &[String]) -> Layer {
        let (name, args) = words.split_first().expect("a command has a name");

        match WRAPPERS.iter().find(|w| w.names.contains(&name.as_str())) {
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
    /// Rewrites old spellings getopts doesn't read into ones it does.
    normalize: fn(&[String]) -> Vec<String>,
    /// Whether the options make it a wrapper: `command -v` describes instead of running,
    /// and `nice -n abc` fails without running anything.
    accepts: fn(&Matches) -> bool,
    /// The time limit it sets, for `timeout`.
    limit: Option<fn(&Matches, &[String]) -> Timeout>,
}

impl Syntax {
    fn peel(&self, args: &[String]) -> Layer {
        let Some(matches) = self.options.parse(&(self.normalize)(args)) else {
            return Layer::Unreadable;
        };
        if !(self.accepts)(&matches) {
            return Layer::Unreadable;
        }
        // A wrapper with nothing to run is just a command (`timeout 5`, `nice`).
        if matches.free.len() <= self.operands {
            return Layer::Command;
        }

        let (operands, command) = matches.free.split_at(self.operands);
        let limit = self.limit.map(|limit| limit(&matches, operands));

        Layer::Wrapper(limit, command.to_vec())
    }

    /// GNU `nice`'s old `-N` and `--N` forms, as `-n N` and `-n -N`.
    fn old_nice_spelling(args: &[String]) -> Vec<String> {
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
    }
}

/// The wrappers looked past, with the options of their GNU coreutils versions (BSD `nice`
/// has only `-n`; the `time` keyword's only option is bash's `-p`).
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
        normalize: <[String]>::to_vec,
        accepts: |_| true,
        limit: Some(Timeout::read),
    },
    Syntax {
        names: &["nice"],
        options: Spec(&[Opt::value("n", "adjustment")]),
        operands: 0,
        normalize: Syntax::old_nice_spelling,
        accepts: |m| {
            m.opt_strs("adjustment")
                .iter()
                .all(|a| a.parse::<i32>().is_ok())
        },
        limit: None,
    },
    Syntax {
        names: &["stdbuf"],
        options: Spec(&[
            Opt::value("i", "input"),
            Opt::value("o", "output"),
            Opt::value("e", "error"),
        ]),
        operands: 0,
        normalize: <[String]>::to_vec,
        accepts: |_| true,
        limit: None,
    },
    Syntax {
        names: &["time"],
        options: Spec(&[Opt::flag("p", "")]),
        operands: 0,
        normalize: <[String]>::to_vec,
        accepts: |_| true,
        limit: None,
    },
    Syntax {
        names: &["command"],
        options: Spec(&[Opt::flag("p", ""), Opt::flag("v", ""), Opt::flag("V", "")]),
        operands: 0,
        normalize: <[String]>::to_vec,
        accepts: |m| !m.opt_present("v") && !m.opt_present("V"),
        limit: None,
    },
    Syntax {
        names: &["nohup", "noglob"],
        options: Spec(&[]),
        operands: 0,
        normalize: <[String]>::to_vec,
        accepts: |_| true,
        limit: None,
    },
];
